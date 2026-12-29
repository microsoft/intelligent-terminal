"""Markdown boundary and compiled-graph regression tests, not model evaluation."""
import importlib.util
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
import zipfile
from unittest.mock import patch

import yaml

ROOT = Path(__file__).parents[4]
SPEC = importlib.util.spec_from_file_location(
    "handoff", Path(__file__).parents[1] / "accessibility_handoff.py"
)
handoff = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(handoff)
CHANGED = {"src/cascadia/TerminalApp/Test.xaml", "src/cascadia/TerminalApp/en-GB.resw"}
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

    def test_context_is_consumed_and_uploaded_by_current_deep_producer(self):
        source = (ROOT / ".github/workflows/ghaw-pr-accessibility.md").read_text(encoding="utf-8")
        self.assertIn("fromJSON(github.event.inputs.pull_request).number", source)
        self.assertIn("accessibility_handoff.py context", source)
        self.assertIn("known/repeated", source)
        self.assertIn("do not suppress a still-present", source)
        self.assertIn("coverage limits into the agent-written summary", source)
        workflow = yaml.safe_load((ROOT / ".github/workflows/ghaw-pr-accessibility.lock.yml").read_text(
            encoding="utf-8"))
        upload = next(s for s in workflow["jobs"]["agent"]["steps"]
                      if s.get("name") == "Upload deep review evidence even when incomplete")
        self.assertIn("/prior-reviews.json", upload["with"]["path"])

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
    def test_three_routes_preserve_original_uncertainty(self):
        for route in ("Related", "None", "Uncertain"):
            original = f"# {route}\n\nCannot establish runtime impact from the diff.\n\n- `src/cascadia/TerminalApp/Test.xaml`\n"
            self.assertEqual(route, handoff.triage(original, CHANGED))
            self.assertIn("Cannot establish", original)

    def test_benign_comment_and_link_rewording_can_be_none_without_evidence_forms(self):
        self.assertEqual("None", handoff.triage(
            "# None\n\nOnly a XAML comment and en-GB documentation link text changed.\n",
            CHANGED,
        ))

    def test_uncertain_does_not_require_candidates_or_further_investigation(self):
        self.assertEqual("Uncertain", handoff.triage("# Uncertain\n\nImpact unclear.\n", CHANGED))

    def test_malformed_routes_fail_closed(self):
        for text in ("", "None", "# NONE\n\nReason", "# None\n",
                     "# Related\n\nReason", "# None\n\n- `unrelated/file`",
                     '# None\n\nReason\n\n- `$(touch bad)`',
                     "# None\n\nReason\n\n- `src/cascadia/TerminalApp/Test.xaml`\n- `src/cascadia/TerminalApp/Test.xaml`"):
            with self.subTest(text=text), self.assertRaises(ValueError):
                handoff.triage(text, CHANGED)

    def test_native_requires_explicit_supported_selection(self):
        handoff.native("# Native checks: Axe.Windows\n\nRelevant settings UIA changes.")
        handoff.native("# Native checks: None\n\nSource-only change.")
        for text in ("", "# Uncertain\n\nMaybe native", "# Native checks: None",
                     "# Native checks: Axe.Windows\n\n", "# Native checks: Other\n\nReason"):
            with self.subTest(text=text), self.assertRaises(ValueError):
                handoff.native(text)

    def test_oversized_handoffs_rejected(self):
        with self.assertRaises(ValueError):
            handoff.triage("# None\n\n" + "x" * 16384, CHANGED)
        with self.assertRaises(ValueError):
            handoff.native("# Native checks: None\n\n" + "x" * 16384)


class ProducerOutputTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.revision = subprocess.check_output(
            ["git", "rev-parse", "HEAD"], cwd=ROOT, text=True).strip()

    def setUp(self):
        self.directory = tempfile.TemporaryDirectory(dir=ROOT, prefix=".handoff-test-")
        self.addCleanup(self.directory.cleanup)
        self.root = Path(self.directory.name)
        self.queue = self.root / "safeoutputs.jsonl"
        self.queue.write_text('{"type":"noop"}\n', encoding="utf-8")
        self.summary = self.root / "deep-summary.md"
        self.report = {
            "version": 1, "source_sha": "a" * 40, "review_checks": [],
            "runtime_checks": [], "findings": [], "dismissed_signals": [], "patch_files": [],
        }
        (self.root / "final.json").write_text(json.dumps(self.report), encoding="utf-8")
        self.summary.write_text(SUMMARY, encoding="utf-8")
        (self.root / "native-checks.md").write_text(
            "# Native checks: None\n\nActual source-only selection.\n", encoding="utf-8")

    def run_producer(self, kind, path, outcome="success"):
        revisions = ["--base", self.revision, "--head", self.revision] if kind == "triage" else []
        return subprocess.run(
            [sys.executable, str(SPEC.origin), kind, str(path),
             "--producer-outcome", outcome, "--safe-outputs", str(self.queue), *revisions],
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
        triage = self.root / "triage.md"
        original = "# None\n\nActual source diff has no changes.\n"
        triage.write_text(original, encoding="utf-8")
        result = self.run_producer("triage", triage)
        self.assertEqual(0, result.returncode, result.stderr)
        self.assertEqual("None\n", result.stdout)
        self.assertEqual(original, triage.read_text(encoding="utf-8"))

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
        for kind, path in (("deep", self.root), ("triage", self.root / "triage.md")):
            path_to_write = path if kind == "triage" else None
            if path_to_write:
                path_to_write.write_text("# None\n\nActual decision.\n", encoding="utf-8")
            for outcome in ("failure", "cancelled", "skipped", ""):
                with self.subTest(kind=kind, outcome=outcome):
                    self.assert_no_result(self.run_producer(kind, path, outcome))
        self.assertEqual(SUMMARY, self.summary.read_text(encoding="utf-8"))

    def test_complete_analysis_is_retained_when_a_later_stage_fails(self):
        triage = self.root / "triage.md"
        triage.write_text("# None\n\nActual source diff has no changes.\n", encoding="utf-8")
        for kind, path in (("triage", triage), ("deep", self.root)):
            with self.subTest(kind=kind):
                produced = self.run_producer(kind, path)
                self.assertEqual(0, produced.returncode, produced.stderr)
                later = subprocess.run(
                    [sys.executable, "-c", "raise RuntimeError('later validation failed')"],
                    capture_output=True, text=True, check=False)
                self.assertNotEqual(0, later.returncode)
                self.assertNotIn("No result", produced.stdout + produced.stderr)
                self.assertEqual(0, self.run_producer(kind, path).returncode)
        self.assertEqual(SUMMARY, self.summary.read_text(encoding="utf-8"))

    def test_real_producer_process_failure_leaves_diagnostics_not_a_successful_handoff(self):
        for kind, filename, content in (
            ("triage", "triage.md", "# None\n\nA file written before the crash.\n"),
            ("deep", "final.json", json.dumps(self.report)),
        ):
            with self.subTest(kind=kind):
                crashed = subprocess.run(
                    [sys.executable, "-c",
                     "from pathlib import Path; import sys; "
                     "Path(sys.argv[1]).write_text(sys.argv[2], encoding='utf-8'); "
                     "raise RuntimeError('producer crashed after writing')",
                     filename, content],
                    cwd=self.root, capture_output=True, text=True, check=False,
                )
                self.assertNotEqual(0, crashed.returncode)
                self.assertIn("producer crashed after writing", crashed.stderr)
                path = self.root if kind == "deep" else self.root / filename
                self.assert_no_result(self.run_producer(
                    kind, path, "success" if crashed.returncode == 0 else "failure"))
                self.assertEqual(content, (self.root / filename).read_text(encoding="utf-8"))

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

    def test_native_incomplete_and_missing_queue_override_plausible_files(self):
        for text in (None, "", '{"items":[]}\n', 'invalid\n',
                     '{"type":"report_incomplete","reason":"infrastructure_error"}\n',
                     '{"type":"missing_data"}\n', '{"type":"missing_tool"}\n'):
            with self.subTest(text=text):
                self.queue.unlink(missing_ok=True)
                if text is not None:
                    self.queue.write_text(text, encoding="utf-8")
                self.assert_no_result(self.run_producer("deep", self.root))

    def test_missing_or_empty_triage_is_not_none_or_uncertain(self):
        triage = self.root / "triage.md"
        for text in (None, "", " \n"):
            with self.subTest(text=text):
                triage.unlink(missing_ok=True)
                if text is not None:
                    triage.write_text(text, encoding="utf-8")
                self.assert_no_result(self.run_producer("triage", triage))


class CompiledGraphTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.jobs = yaml.safe_load((ROOT / ".github/workflows/ghaw-pr-accessibility.lock.yml").read_text(
            encoding="utf-8"))["jobs"]

    def test_none_skips_deep_related_and_uncertain_are_forwarded(self):
        condition = self.jobs["agent"]["if"]
        self.assertIn("needs.triage-route.result == 'success'", condition)
        self.assertIn("outputs.route == 'Related'", condition)
        self.assertIn("outputs.route == 'Uncertain'", condition)
        self.assertNotIn("outputs.route == 'None'", condition)
        self.assertIn("triage-route", self.jobs["agent"]["needs"])
        route = self.jobs["triage-route"]
        self.assertIn("triage", route["needs"])
        self.assertIn("steps.route.outputs.route", route["outputs"]["route"])

    def test_native_ci_consumption_is_independent_of_deep_selection(self):
        self.assertNotIn("native-selection", self.jobs)
        self.assertNotIn("native-evidence", self.jobs)
        self.assertNotIn("native-runtime", self.jobs)
        job = self.jobs["agent"]
        native = next(step for step in job["steps"]
                      if step.get("name") == "Download original-head CI native evidence")
        self.assertNotIn("if", native)
        self.assertEqual("${{ github.event.inputs.ci_run_id }}", native["with"]["run-id"])
        self.assertEqual("${{ needs.admission.outputs.native_artifact_id }}", native["with"]["artifact-ids"])
        self.assertNotIn("name", native["with"])
        self.assertEqual("read", job["permissions"]["actions"])

    def test_native_selection_requires_complete_deep_production(self):
        check = next(step for step in self.jobs["agent"]["steps"]
                     if step.get("id") == "actual-output")
        self.assertIn('accessibility_handoff.py" deep', check["run"])
        self.assertIn('--producer-outcome "$PRODUCER_OUTCOME"', check["run"])
        # A file left by a crashed producer is diagnostic, not a valid decision.
        self.assertIn("needs.agent.result == 'success'", self.jobs["safe_outputs"]["if"])
        upload = next(step for step in self.jobs["agent"]["steps"]
                      if step.get("name") == "Upload deep review evidence even when incomplete")
        self.assertIn("always()", upload["if"])

    def test_all_costly_entrypoints_require_ci_admission(self):
        self.assertIn("admission", self.jobs["triage"]["needs"])
        self.assertIn("needs.admission.outputs.applicable == 'true'", self.jobs["triage"]["if"])
        self.assertIn("admission", self.jobs["agent"]["needs"])
        self.assertNotIn("deep-admission", self.jobs)
        admission = self.jobs["admission"]["steps"][-1]
        self.assertIn("verifyCiSecurity({", admission["with"]["script"])
        self.assertIn("producerJob: 'native / Native accessibility / Native Axe.Windows smoke'", admission["with"]["script"])
        self.assertIn("ci-accessibility-native-${run.id}-${producer.run_attempt}", admission["with"]["script"])
        self.assertIn("String(verified.artifacts[0].id)", admission["with"]["script"])
        self.assertEqual("${{ steps.admit.outputs.native_artifact_id }}",
                         self.jobs["admission"]["outputs"]["native_artifact_id"])
        controller = yaml.safe_load((ROOT / ".github/workflows/ghaw-pr-accessibility-controller.yml").read_text())
        # PyYAML's YAML 1.1 parser represents the Actions `on` key as True.
        self.assertEqual(["PR CI"], controller[True]["workflow_run"]["workflows"])
        worker = yaml.safe_load((ROOT / ".github/workflows/ghaw-pr-accessibility.lock.yml").read_text(encoding="utf-8"))
        self.assertNotIn("pull_request", worker[True])
        self.assertIn("workflow_dispatch", worker[True])

    def test_native_discovery_is_not_a_second_publication_gate(self):
        dependencies = self.jobs["safe_outputs"]["needs"]
        self.assertNotIn("native-runtime", dependencies)
        self.assertNotIn("native-selection", dependencies)

    def test_native_consumer_uses_pinned_cross_run_download_before_models(self):
        steps = self.jobs["agent"]["steps"]
        download = next(step for step in steps
                        if step.get("name") == "Download original-head CI native evidence")
        self.assertRegex(download["uses"], r"^actions/download-artifact@[0-9a-f]{40}$")
        self.assertEqual("${{ github.token }}", download["with"]["github-token"])
        self.assertNotIn("published-sha", str(download))
        execution = next(step for step in steps if step.get("id") == "agentic_execution")
        self.assertLess(steps.index(download), steps.index(execution))
        publication = self.jobs["publication-admission"]
        self.assertIn("agent", publication["needs"])
        script = publication["steps"][-1]["run"]
        self.assertIn("verifyCiSecurity({", script)
        self.assertIn('producerJob: "native / Native accessibility / Native Axe.Windows smoke"', script)
        self.assertIn("publication-admission", self.jobs["safe_outputs"]["needs"])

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

    def test_controller_bot_is_authorized_but_ci_admission_still_gates_models(self):
        jobs = yaml.safe_load((ROOT / self.jobs["triage"]["uses"]).read_text(encoding="utf-8"))["jobs"]
        membership = next(step for step in jobs["pre_activation"]["steps"] if step.get("id") == "check_membership")
        self.assertEqual("github-actions[bot]", membership["env"]["GH_AW_ALLOWED_BOTS"])
        self.assertNotIn("read", membership["env"]["GH_AW_REQUIRED_ROLES"])
        self.assertNotIn("admission", jobs)

    def test_reusable_workflow_permissions_fit_callers(self):
        levels = {"none": 0, "read": 1, "write": 2}
        for job_id, caller in self.jobs.items():
            if "uses" not in caller:
                continue
            child = yaml.safe_load((ROOT / caller["uses"].removeprefix("./")).read_text(encoding="utf-8"))
            for child_id, job in child["jobs"].items():
                requested = job.get("permissions", child.get("permissions", {}))
                for permission, level in requested.items():
                    with self.subTest(caller=job_id, child=child_id, permission=permission):
                        self.assertLessEqual(levels[level], levels[caller["permissions"].get(permission, "none")])
            # The artifact conclusion handler needs actions:write at the caller
            # ceiling, never on the model job. No reusable job may publish issues.
            self.assertNotIn("issues", child["jobs"]["agent"]["permissions"])
            self.assertIn(child["jobs"]["agent"]["permissions"].get("actions"), (None, "read"))
            self.assertNotIn("issues", caller["permissions"])

    def test_model_triage_extraction_cannot_replace_verified_ci_native_evidence(self):
        steps = self.jobs["agent"]["steps"]
        native = next(s for s in steps if s.get("name") == "Download original-head CI native evidence")
        triage = next(s for s in steps if s.get("name") == "Download original triage")
        native_path = native["with"]["path"]
        triage_path = triage["with"]["path"]
        self.assertTrue(native_path.endswith("/native"))
        self.assertEqual(native_path.removesuffix("/native") + "/triage-input", triage_path)
        route = next(s for s in self.jobs["triage-route"]["steps"] if "download-artifact@" in s.get("uses", ""))
        self.assertEqual(triage_path, route["with"]["path"])
        producer = yaml.safe_load((ROOT / ".github/workflows/ghaw-pr-accessibility-triage.lock.yml").read_text(
            encoding="utf-8"))["jobs"]["agent"]
        upload = next(s for s in producer["steps"] if s.get("name") == "Preserve original triage even when invalid")
        self.assertEqual(["/triage.md"],
                         ["/" + line.rsplit("/", 1)[-1] for line in upload["with"]["path"].splitlines()])
        # A hostile extra native member in a retained/model-authored artifact
        # still stays in the triage namespace, even though producer scope now
        # prevents publishing it. Use the actual compiled destination suffix.
        with tempfile.TemporaryDirectory(dir=ROOT, prefix=".handoff-test-") as directory:
            root = Path(directory)
            verified = root / "native/fre/result.json"
            verified.parent.mkdir(parents=True)
            verified.write_text("verified original CI result")
            archive = root / "triage.zip"
            with zipfile.ZipFile(archive, "w") as stream:
                stream.writestr("triage.md", "# None\n\nUntrusted model handoff.\n")
                stream.writestr("native/fre/result.json", "forged PASS")
            target = root / triage_path.rsplit("/", 1)[-1]
            with zipfile.ZipFile(archive) as stream:
                stream.extractall(target)
            self.assertEqual("verified original CI result", verified.read_text())
            self.assertEqual("forged PASS", (target / "native/fre/result.json").read_text())

    def test_native_selection_output_stays_at_explicit_run_root_after_triage_isolation(self):
        source = (ROOT / ".github/workflows/ghaw-pr-accessibility.md").read_text(encoding="utf-8")
        self.assertIn("Supply the `native_checks_markdown` field to `submit-accessibility-report`", source)
        self.assertNotIn("beside the triage", source)
        check = next(s for s in self.jobs["agent"]["steps"] if s.get("id") == "actual-output")
        self.assertIn('"Generated Files/$ACCESSIBILITY_RUN"', check["run"])
        upload = next(s for s in self.jobs["agent"]["steps"]
                      if s.get("name") == "Upload deep review evidence even when incomplete")
        self.assertIn("/native-checks.md", upload["with"]["path"])
        self.assertNotIn("/triage-input/native-checks.md", upload["with"]["path"])

    def test_domain_outputs_are_generated_and_not_publication_paths(self):
        deep = (ROOT / ".github/workflows/ghaw-pr-accessibility.md").read_text(encoding="utf-8")
        self.assertNotIn("/tmp/gh-aw/accessibility/", deep)
        self.assertIn("submit-accessibility-report", deep)
        self.assertIn("--same-repo false", deep)
        self.assertNotIn("push-to-pull-request-branch", deep)
        self.assertNotIn("framework-configuration.patch", deep)


if __name__ == "__main__":
    unittest.main()
