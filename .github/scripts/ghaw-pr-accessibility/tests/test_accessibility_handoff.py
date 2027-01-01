"""Markdown boundary and compiled-graph regression tests, not model evaluation."""
import importlib.util
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

import yaml

ROOT = Path(__file__).parents[4]
SPEC = importlib.util.spec_from_file_location(
    "handoff", Path(__file__).parents[1] / "accessibility_handoff.py"
)
handoff = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(handoff)
SUMMARY = "## Outcome\nActual review.\n\n## Results\nNo findings.\n\n## Human action and limits\nRuntime gaps remain.\n"


class ReviewContextTests(unittest.TestCase):
    def test_existing_context_preserves_reply_disposition_and_immutable_source(self):
        comments = [{"id": 2, "in_reply_to_id": 1, "body": "Fixed in exact-sha.",
                     "commit_id": "b" * 40, "path": "TabStrip.cpp",
                     "html_url": "https://example.invalid/reply", "user": {"login": "maintainer"}}]
        with patch.object(handoff.subprocess, "check_output",
                          return_value=json.dumps(comments).encode()) as fetch:
            context = handoff.prior_reviews("microsoft/intelligent-terminal", 1365)
        self.assertEqual("available", context["coverage"])
        self.assertEqual(1, context["comments"][0]["in_reply_to_id"])
        self.assertEqual(comments[0]["body"], context["comments"][0]["body"])
        self.assertEqual(comments[0]["html_url"], context["comments"][0]["html_url"])
        self.assertEqual("https://github.com/microsoft/intelligent-terminal/commit/" + "b" * 40,
                         context["comments"][0]["source_commit_url"])
        self.assertIn("per_page=20&sort=updated&direction=desc", fetch.call_args.args[0][-1])

    def test_missing_malformed_and_clipped_context_never_establishes_novelty(self):
        for error in (subprocess.TimeoutExpired("gh", 30), OSError("unavailable"), ValueError("JSON")):
            with self.subTest(error=type(error).__name__), patch.object(
                    handoff.subprocess, "check_output", side_effect=error):
                result = handoff.prior_reviews("owner/repo", 1)
                self.assertEqual("unavailable", result["coverage"])
                self.assertIn("unknown", result["reason"])
        for response in ({}, [None], [{"body": 1}], [{"user": None}]):
            with self.subTest(response=response), patch.object(
                    handoff.subprocess, "check_output", return_value=json.dumps(response).encode()):
                self.assertEqual("unavailable", handoff.prior_reviews("owner/repo", 1)["coverage"])
        for response in ([{}] * 21, [{"body": "x" * 3000}]):
            with patch.object(handoff.subprocess, "check_output", return_value=json.dumps(response).encode()):
                result = handoff.prior_reviews("owner/repo", 1)
                self.assertEqual("limited", result["coverage"])
                self.assertLessEqual(len(result["comments"]), 20)
                self.assertTrue(all(len(item["body"]) <= 2000 for item in result["comments"]))
        for repository, number in (("bad/repo/path", 1), ("owner/repo", 0)):
            with self.assertRaises(ValueError):
                handoff.prior_reviews(repository, number)

    def test_context_is_consumed_and_staged_on_readonly_mount(self):
        source = (ROOT / ".github/workflows/ghaw-pr-accessibility.md").read_text(encoding="utf-8")
        self.assertIn("needs.prepare.outputs.pr_number", source)
        self.assertIn("accessibility_handoff.py context", source)
        self.assertIn("/tmp/gh-aw/accessibility-review:ro", source)
        self.assertIn("prior-reviews.json", source)

    def test_actual_native_receipt_retains_failed_and_skipped_current_ci_stages(self):
        workflow = yaml.safe_load((ROOT / ".github/workflows/native-accessibility.yml").read_text())
        steps = workflow["jobs"]["native-smoke"]["steps"]
        record = next(s for s in steps if s.get("name") == "Record native discovery outcomes")
        self.assertEqual("always()", record["if"])
        self.assertLess(steps.index(record), next(i for i, s in enumerate(steps)
                        if s.get("name") == "Upload native accessibility evidence"))
        defaults = {f"{name}_OUTCOME": "success" for name in
                    ("PAYLOAD", "AXE", "DEPENDENCIES", "FRE", "AGENTS", "FRE_SETTINGS", "SIDEBAR")}
        cases = [({}, "scan-results-available"),
                 ({key: "failure" if key == "PAYLOAD_OUTCOME" else "skipped" for key in defaults}, "incomplete")]
        cases += [({key: value}, "incomplete") for key in defaults
                  for value in ("failure", "skipped", "cancelled", "")]
        for overrides, expected in cases:
            with self.subTest(overrides=overrides), tempfile.TemporaryDirectory(dir=ROOT) as directory:
                result = subprocess.run(
                    ["pwsh", "-NoProfile", "-NonInteractive", "-Command", record["run"]],
                    capture_output=True, text=True, timeout=30,
                    env={**os.environ, **defaults, **overrides, "ACCESSIBILITY_RESULTS": directory,
                         "SOURCE_SHA": "a" * 40, "TRUSTED_SHA": "b" * 40,
                         "GITHUB_RUN_ID": "123", "GITHUB_RUN_ATTEMPT": "2"})
                self.assertEqual(0, result.returncode, result.stderr)
                receipt = json.loads((Path(directory) / "native-outcome.json").read_text(encoding="utf-8-sig"))
                self.assertEqual(expected, receipt["status"])
                self.assertEqual(["fre", "agents", "fre-settings", "sidebar"], receipt["selected_surfaces"])
                self.assertEqual("a" * 40, receipt["source_sha"])
                for key, value in overrides.items():
                    stage = key.removesuffix("_OUTCOME").lower().replace("_", "-")
                    self.assertEqual(value, {**receipt["stages"], **receipt["scans"]}[stage])


class MarkdownHandoffTests(unittest.TestCase):
    def test_native_requires_explicit_supported_selection(self):
        handoff.native("# Native checks: Axe.Windows\n\nRelevant settings UIA changes.")
        handoff.native("# Native checks: None\n\nSource-only change.")
        for text in ("", "# Uncertain\n\nMaybe native", "# Native checks: None",
                     "# Native checks: Axe.Windows\n\n", "# Native checks: Other\n\nReason"):
            with self.subTest(text=text), self.assertRaises(ValueError):
                handoff.native(text)

    def test_oversized_handoffs_rejected(self):
        with self.assertRaises(ValueError):
            handoff.native("# Native checks: None\n\n" + "x" * 16384)

    def test_require_axe_and_citation_enforced(self):
        with self.assertRaises(ValueError):
            handoff.native("# Native checks: None\n\nSkipped.", require_axe=True)
        handoff.native("# Native checks: Axe.Windows\n\nReviewed CI Axe output.", require_axe=True)
        with self.assertRaises(ValueError):
            handoff.validate_axe_citation("## Outcome\nNo findings.", ci_run_id="987")
        with self.assertRaises(ValueError):
            handoff.validate_axe_citation("## Outcome\nReviewed Axe.Windows without run id.", ci_run_id="987")
        handoff.validate_axe_citation("## Outcome\nReviewed Axe.Windows evidence from CI run 987.", ci_run_id="987")


class ProducerOutputTests(unittest.TestCase):
    def setUp(self):
        self.directory = tempfile.TemporaryDirectory(dir=ROOT, prefix=".handoff-test-")
        self.addCleanup(self.directory.cleanup)
        self.root = Path(self.directory.name)
        self.summary = self.root / "deep-summary.md"
        self.report = {
            "version": 1, "source_sha": "a" * 40, "review_checks": [],
            "runtime_checks": [], "findings": [], "dismissed_signals": [], "patch_files": [],
        }
        (self.root / "final.json").write_text(json.dumps(self.report), encoding="utf-8")
        self.summary.write_text(SUMMARY, encoding="utf-8")
        (self.root / "native-checks.md").write_text(
            "# Native checks: None\n\nActual source-only selection.\n", encoding="utf-8")

    def run_producer(self, kind, path, outcome="success", no_axe=False):
        return subprocess.run(
            [sys.executable, str(SPEC.origin), kind, str(path),
             "--producer-outcome", outcome, *(["--no-axe"] if no_axe else [])],
            capture_output=True, text=True, cwd=ROOT, check=False,
        )

    def assert_no_result(self, result):
        self.assertNotEqual(0, result.returncode)
        self.assertEqual("", result.stdout)
        self.assertIn("No result:", result.stderr)

    def test_complete_real_files_are_accepted_unchanged(self):
        result = self.run_producer("deep", self.root)
        self.assertEqual(0, result.returncode, result.stderr)
        self.assertEqual("Complete\n", result.stdout)
        self.assertEqual(SUMMARY, self.summary.read_text(encoding="utf-8"))

    def test_compact_no_finding_report_keeps_optional_records_optional(self):
        compact = dict(self.report)
        del compact["review_checks"]
        del compact["dismissed_signals"]
        report = self.root / "final.json"
        original = json.dumps(compact)
        report.write_text(original, encoding="utf-8")
        result = self.run_producer("deep", self.root)
        self.assertEqual(0, result.returncode, result.stderr)
        self.assertEqual("Complete\n", result.stdout)
        self.assertEqual(original, report.read_text(encoding="utf-8"))

    def test_only_read_only_findings_can_complete_the_hosted_handoff(self):
        report = self.root / "final.json"
        report.write_text(json.dumps({**self.report, "findings": [{"disposition": "remaining"}]}),
                          encoding="utf-8")
        self.assertEqual(0, self.run_producer("deep", self.root).returncode)
        for repair in (
            {"patch_files": ["source.cpp"]},
            {"findings": [{"disposition": "fixed"}]},
            {"findings": [{"disposition": "remaining", "repair_recipe": "example"}]},
        ):
            with self.subTest(repair=repair):
                report.write_text(json.dumps({**self.report, **repair}), encoding="utf-8")
                self.assert_no_result(self.run_producer("deep", self.root))

    def test_crashed_cancelled_or_unknown_producer_cannot_reuse_complete_files(self):
        for outcome in ("failure", "cancelled", "skipped", ""):
            with self.subTest(outcome=outcome):
                self.assert_no_result(self.run_producer("deep", self.root, outcome))
        self.assertEqual(SUMMARY, self.summary.read_text(encoding="utf-8"))

    def test_complete_analysis_is_retained_when_a_later_stage_fails(self):
        produced = self.run_producer("deep", self.root)
        self.assertEqual(0, produced.returncode, produced.stderr)
        later = subprocess.run(
            [sys.executable, "-c", "raise RuntimeError('later validation failed')"],
            capture_output=True, text=True, check=False)
        self.assertNotEqual(0, later.returncode)
        self.assertNotIn("No result", produced.stdout + produced.stderr)
        self.assertEqual(0, self.run_producer("deep", self.root).returncode)
        self.assertEqual(SUMMARY, self.summary.read_text(encoding="utf-8"))

    def test_real_producer_process_failure_leaves_diagnostics_not_a_successful_handoff(self):
        crashed = subprocess.run(
            [sys.executable, "-c",
             "from pathlib import Path; import sys; "
             "Path('final.json').write_text(sys.argv[1], encoding='utf-8'); "
             "raise RuntimeError('producer crashed after writing')", json.dumps(self.report)],
            cwd=self.root, capture_output=True, text=True, check=False,
        )
        self.assertNotEqual(0, crashed.returncode)
        self.assertIn("producer crashed after writing", crashed.stderr)
        self.assert_no_result(self.run_producer("deep", self.root, "failure"))
        self.assertEqual(self.report, json.loads((self.root / "final.json").read_text(encoding="utf-8")))

    def test_human_markdown_presentation_is_not_a_machine_contract(self):
        for text in ("# Accessibility summary\n\n" + SUMMARY,
                     "Review completed.\n\n## Limits\nRuntime gaps.\n\n## Findings\nNo findings.\n",
                     "No findings; runtime validation remains with the reviewer.\n"):
            with self.subTest(text=text):
                original = text.encode("utf-8")
                self.summary.write_bytes(original)
                result = self.run_producer("deep", self.root)
                self.assertEqual(0, result.returncode, result.stderr)
                self.assertEqual(original, self.summary.read_bytes())

    def test_missing_empty_and_invalid_final_outputs_never_generate_replacements(self):
        for text in (None, "", " \n", "\ufeff", "\ufeff \t\n", "\ufeff\ufeff", "\ufeff\ufeff \t\n"):
            with self.subTest(text=text):
                self.summary.unlink(missing_ok=True)
                if text is not None:
                    self.summary.write_text(text, encoding="utf-8")
                self.assert_no_result(self.run_producer("deep", self.root))
                if text is None:
                    self.assertFalse(self.summary.exists())
                else:
                    self.assertEqual(text, self.summary.read_text(encoding="utf-8"))

    def test_nonempty_bom_output_preserves_original_text_and_bytes(self):
        for text in ("\ufeff" + SUMMARY, "\ufeff \t\n" + SUMMARY, "\ufeff\ufeff" + SUMMARY):
            with self.subTest(text=text):
                original = text.encode("utf-8")
                self.summary.write_bytes(original)
                self.assertEqual(text, handoff.read_output(self.summary, 32768))
                result = self.run_producer("deep", self.root)
                self.assertEqual(0, result.returncode, result.stderr)
                self.assertEqual("Complete\n", result.stdout)
                self.assertEqual(original, self.summary.read_bytes())

    def test_deep_requires_each_actual_file_and_complete_json(self):
        for filename in ("final.json", "deep-summary.md", "native-checks.md"):
            path = self.root / filename
            original = path.read_text(encoding="utf-8")
            for text in (None, "", "{}" if filename == "final.json" else " \n"):
                with self.subTest(filename=filename, text=text):
                    path.unlink(missing_ok=True)
                    if text is not None:
                        path.write_text(text, encoding="utf-8")
                    self.assert_no_result(self.run_producer("deep", self.root))
            path.write_text(original, encoding="utf-8")

    def test_human_output_still_requires_bounded_regular_utf8_files(self):
        for content in (b"x" * 32769, b"\xff"):
            with self.subTest(content=content[:10]):
                self.summary.write_bytes(content)
                self.assert_no_result(self.run_producer("deep", self.root))

    def test_deep_producer_validates_native_selection_without_a_second_job(self):
        path = self.root / "native-checks.md"
        for choice in ("Axe.Windows", "None", "Other", "Uncertain", ""):
            original = f"# Native checks: {choice}\n\nActual evidence selection.\n"
            path.write_text(original, encoding="utf-8")
            result = self.run_producer("deep", self.root)
            with self.subTest(choice=choice):
                if choice in ("Axe.Windows", "None"):
                    self.assertEqual(0, result.returncode, result.stderr)
                    self.assertEqual("Complete\n", result.stdout)
                else:
                    self.assert_no_result(result)
                self.assertEqual(original, path.read_text(encoding="utf-8"))

    def test_unavailable_optional_axe_still_accepts_source_only_review(self):
        result = self.run_producer("deep", self.root, no_axe=True)
        self.assertEqual(0, result.returncode, result.stderr)
        (self.root / "native-checks.md").write_text(
            "# Native checks: Axe.Windows\n\nAxe selection requires an actual CI download.\n", encoding="utf-8")
        self.assert_no_result(self.run_producer("deep", self.root, no_axe=True))


class CompiledGraphTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.jobs = yaml.safe_load((ROOT / ".github/workflows/ghaw-pr-accessibility.lock.yml").read_text(
            encoding="utf-8"))["jobs"]

    def test_one_source_review_requires_admission_and_nonskip_mode(self):
        condition = self.jobs["agent"]["if"]
        self.assertIn("needs.prepare.outputs.admitted == 'true'", condition)
        self.assertIn("needs.prepare.outputs.mode != 'skip'", condition)
        self.assertNotIn("native_artifact_id", condition)
        self.assertFalse(any("uses" in job for job in self.jobs.values()))

    def test_native_ci_consumption_stages_directly_to_readonly_mount(self):
        self.assertNotIn("native-selection", self.jobs)
        self.assertNotIn("native-evidence", self.jobs)
        self.assertNotIn("native-runtime", self.jobs)
        job = self.jobs["agent"]
        native = next(step for step in job["steps"]
                      if step.get("name") == "Download exact-head CI native Axe evidence")
        self.assertIn("needs.prepare.outputs.native_artifact_id != ''", native["if"])
        self.assertEqual("${{ needs.prepare.outputs.ci_run_id }}", native["with"]["run-id"])
        self.assertEqual("${{ needs.prepare.outputs.native_artifact_id }}", native["with"]["artifact-ids"])
        self.assertIn("accessibility-review/native", native["with"]["path"])
        self.assertEqual("read", job["permissions"]["actions"])

    def test_all_costly_entrypoints_require_ci_admission(self):
        self.assertIn("prepare", self.jobs["agent"]["needs"])
        admission = self.jobs["prepare"]["steps"][-2]
        self.assertIn("verifyCiSecurity({", admission["with"]["script"])
        self.assertIn("producerJob: 'native / Native accessibility / Native Axe.Windows smoke'", admission["with"]["script"])
        self.assertEqual("${{ steps.admit.outputs.native_artifact_id }}",
                         self.jobs["prepare"]["outputs"]["native_artifact_id"])
        controller = yaml.safe_load((ROOT / ".github/workflows/ghaw-pr-accessibility-controller.yml").read_text())
        self.assertEqual(["PR CI"], controller[True]["workflow_run"]["workflows"])
        self.assertEqual("./.github/workflows/ghaw-pr-accessibility.lock.yml", controller["jobs"]["review"]["uses"])
        worker = yaml.safe_load((ROOT / ".github/workflows/ghaw-pr-accessibility.lock.yml").read_text(encoding="utf-8"))
        self.assertNotIn("pull_request", worker[True])
        self.assertIn("workflow_call", worker[True])

    def test_publication_uses_native_safe_output_job_without_mcpscripts(self):
        self.assertIn("publish_accessibility_review", self.jobs)
        self.assertIn("require_accessibility_publication", self.jobs)
        pub = self.jobs["publish_accessibility_review"]
        self.assertIn("detection", pub["needs"])
        self.assertIn("agent", pub["needs"])
        source = (ROOT / ".github/workflows/ghaw-pr-accessibility.md").read_text(encoding="utf-8")
        self.assertNotIn("mcp-scripts", source)
        self.assertNotIn("push-to-pull-request-branch", source)

    def test_existing_parallel_ci_build_publishes_payload_without_a_second_build(self):
        ci = yaml.safe_load((ROOT / ".github/workflows/pr-ci-native.yml").read_text(encoding="utf-8"))
        self.assertEqual("performance-scope", ci["jobs"]["cpp"]["needs"])
        self.assertEqual("performance-scope", ci["jobs"]["rust"]["needs"])
        steps = ci["jobs"]["cpp"]["steps"]
        names = [step["name"] for step in steps]
        self.assertLess(names.index("Build production Terminal and C++ tests"),
                        names.index("Stage complete original-head TestHost layout"))
        units_id, units = next((key, job) for key, job in ci["jobs"].items()
                               if job.get("name") == "C++ unit tests")
        self.assertIn("cpp", units["needs"])
        self.assertNotIn("Build production Terminal and C++ tests", str(units))
        self.assertIn("Test all C++ units", str(units))
        native = next(job for job in ci["jobs"].values() if job.get("name") == "Native accessibility")
        self.assertIn("cpp", native["needs"])
        self.assertNotIn(units_id, native["needs"])
        for name in ("Stage complete original-head TestHost layout", "Publish accessibility TestHost payload"):
            self.assertIn("steps.accessibility-scope.outputs.required == 'true'",
                          next(step for step in steps if step["name"] == name)["if"])
        build = next(step for step in steps if step["name"] == "Build production Terminal and C++ tests")
        self.assertEqual(1, build["run"].count(r"Terminal\Tests\TestHostApp"))


if __name__ == "__main__":
    unittest.main()
