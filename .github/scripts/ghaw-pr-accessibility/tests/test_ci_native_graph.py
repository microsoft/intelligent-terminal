"""CI topology and retained execution contracts; no builds or desktop interaction."""
import json
from pathlib import Path
import subprocess
import unittest
import yaml

ROOT = Path(__file__).parents[4]


class CiNativeGraphTests(unittest.TestCase):
    def setUp(self):
        self.ci = yaml.safe_load((ROOT / ".github/workflows/pr-ci.yml").read_text(encoding="utf-8"))
        self.assertEqual("./.github/workflows/pr-ci-native.yml", self.ci["jobs"]["native"]["uses"])
        self.jobs = yaml.safe_load((ROOT / ".github/workflows/pr-ci-native.yml").read_text(encoding="utf-8"))["jobs"]
        self.native = yaml.safe_load((ROOT / ".github/workflows/native-accessibility.yml").read_text(encoding="utf-8"))

    def test_single_build_then_sibling_consumers_with_independent_rust(self):
        self.assertEqual({"performance-scope", "cpp", "cpp-tests", "axe", "rust"}, set(self.jobs))
        self.assertEqual("${{ steps.scope.outputs.skip_builds }}",
                         self.jobs["performance-scope"]["outputs"]["skip_builds"])
        for job in ("cpp", "rust"):
            self.assertEqual("performance-scope", self.jobs[job]["needs"])
            self.assertEqual("${{ !cancelled() && (needs.performance-scope.result != 'success' || "
                             "needs.performance-scope.outputs.skip_builds != 'true') }}", self.jobs[job]["if"])
            self.assertEqual("needs.performance-scope.result != 'success'", self.jobs[job]["steps"][0]["if"])
        for job in ("cpp-tests", "axe"):
            self.assertEqual(["cpp"], self.jobs[job]["needs"])
        self.assertIn("!cancelled() && needs.cpp.outputs.units == 'true'", self.jobs["cpp-tests"]["if"])
        self.assertEqual("${{ steps.units.outcome == 'success' }}", self.jobs["cpp"]["outputs"]["units"])
        self.assertEqual("needs.cpp.outputs.accessibility == 'true'", self.jobs["axe"]["if"])
        self.assertEqual("${{ steps.accessibility-scope.outputs.required }}", self.jobs["cpp"]["outputs"]["accessibility"])
        self.assertEqual("./.github/workflows/native-accessibility.yml", self.jobs["axe"]["uses"])
        self.assertNotIn("secrets", self.jobs["axe"])
        self.assertEqual({"native-smoke"}, set(self.native["jobs"]))
        self.assertNotIn("needs", self.native["jobs"]["native-smoke"])
        build = self.jobs["cpp"]["steps"]
        names = [s.get("name") for s in build]
        self.assertNotIn("Test all C++ units", names)
        self.assertLess(names.index("Build production Terminal and C++ tests"),
                        names.index("Publish C++ unit test payload"))
        self.assertLess(names.index("Stage complete original-head TestHost layout"),
                        names.index("Publish accessibility TestHost payload"))
        for job in ("cpp-tests",):
            self.assertFalse(any("MSBUILD" in s.get("run", "") or "razzle.cmd" in s.get("run", "")
                                 for s in self.jobs[job]["steps"]))

    def test_native_scope_preserves_only_known_workflow_helper_exemptions(self):
        script = next(step["with"]["script"] for step in self.jobs["performance-scope"]["steps"]
                      if step.get("id") == "scope")
        moved = ".github/scripts/ghaw-pr-localization/verify-localization.ps1"
        old = ".github/skills/ensure-localization/scripts/verify-localization.ps1"
        product = "src/cascadia/TerminalApp/TerminalPage.cpp"

        def change(path, status="modified", **extra):
            return dict(filename=path, status=status, **extra)

        cases = {
            "legacy-only": ([change(old)], True),
            "migrated rename": ([change(moved, "renamed", previous_filename=old)], True),
            "migrated tests": ([change(".github/scripts/ghaw-pr-accessibility/tests/test_ci_native_graph.py"),
                                change(".github/scripts/shared/incremental-review.test.mjs")], True),
            "mixed product diff": ([change(moved), change(product)], False),
            "product rename out": ([change(moved, "renamed", previous_filename=product)], False),
            "product rename in": ([change(product, "renamed", previous_filename=old)], False),
            "native selector": ([change(".github/workflows/pr-ci-native.yml")], False),
            "localization controller": ([change(".github/workflows/ghaw-pr-localization-controller.yml")], False),
            "CI producer": ([change("build/scripts/ci-performance-analysis.test.mjs")], False),
            "formerly non-exempt rename": (
                [change(".github/scripts/ghaw-pr-performance/performance-ci.mjs", "renamed",
                        previous_filename=".github/workflows/ghaw-pr-performance/scripts/performance-ci.mjs")], False),
            "new unrelated helper": ([change(".github/scripts/shared/unknown.mjs")], False),
            "new shared helper": ([change(".github/scripts/shared/review-snapshot.mjs", "added")], False),
            "unknown test under known directory": (
                [change(".github/scripts/ghaw-pr-accessibility/tests/unknown.py", "added")], False),
            "missing rename source": ([change(moved, "renamed")], False),
            "unexpected rename source": ([change(moved, previous_filename=old)], False),
            "unknown status": ([change(moved, "copied", previous_filename=old)], False),
            "malformed path": ([change(".github/scripts/shared/../shared/incremental-review.test.mjs")], False),
            "malformed row": ([change(moved), None], False),
            "empty comparison": ([], False),
            "possibly truncated comparison": ([change(moved)] * 300, False),
            "malformed event head": ([change(moved)], False, {"eventHead": ["b" * 40]}),
            "malformed merge base": ([change(moved)], False, {"mergeBase": ["a" * 40]}),
            "mismatched comparison base": ([change(moved)], False, {"responseBase": "c" * 40}),
            "non-default target": ([change(moved)], False, {"baseRef": "release"}),
        }
        harness = r"""
const fs = require('node:fs');
const { script, cases } = JSON.parse(fs.readFileSync(0, 'utf8'));
const base = 'a'.repeat(40);
const head = 'b'.repeat(40);
const classify = new (Object.getPrototypeOf(async () => {}).constructor)('context', 'github', 'core', script);
(async () => {
  const results = {};
  for (const [name, [files, , {eventHead = head, mergeBase = base, responseBase = base, baseRef = 'main'} = {}]]
    of Object.entries(cases)) {
    const outputs = {};
    const context = {eventName: 'pull_request', repo: {owner: 'example', repo: 'repo'},
      payload: {pull_request: {base: {sha: base, ref: baseRef}, head: {sha: eventHead}},
        repository: {default_branch: 'main'}}};
    const github = {rest: {repos: {compareCommits: async args => {
      if (args.base !== base || args.head !== eventHead) throw Error('Expected immutable PR refs');
      return {data: {base_commit: {sha: responseBase}, merge_base_commit: {sha: mergeBase}, status: 'ahead', files}};
    }}}};
    await classify(context, github, {setOutput: (key, value) => { outputs[key] = value; }, warning() {}});
    results[name] = outputs.skip_builds === 'true';
  }
  console.log(JSON.stringify(results));
})().catch(error => { console.error(error); process.exitCode = 1; });
"""
        actual = json.loads(subprocess.check_output(
            ["node", "-e", harness], input=json.dumps(dict(script=script, cases=cases)), text=True))
        for name, case in cases.items():
            with self.subTest(case=name):
                self.assertEqual(case[1], actual[name])

    def test_original_tests_and_security_artifacts_remain_required(self):
        tests = next(s for s in self.jobs["cpp-tests"]["steps"] if s.get("name") == "Test all C++ units")
        verify = next(s for s in self.jobs["cpp-tests"]["steps"]
                      if s.get("name") == "Verify ordinary unit test completeness")
        self.assertIn("Missing ordinary C++ unit test", verify["run"])
        self.assertIn("Missing TAEF runner", verify["run"])
        self.assertIn("-MatchPattern '*unit.test*.dll'", tests["run"])
        self.assertIn("'/testTimeout:0:00:30','/sessionTimeout:0:15:00'", tests["run"])
        rust = next(s for s in self.jobs["rust"]["steps"] if s.get("name") == "Test all x64 Rust units")
        self.assertIn("tools\\wta\\Cargo.toml", rust["run"])
        self.assertIn("installer\\bootstrap\\Cargo.toml", rust["run"])
        self.assertIn("test --locked --bins --target x86_64-pc-windows-msvc", rust["run"])
        for job, language in (("cpp", "cpp"), ("rust", "rust")):
            uploads = [s for s in self.jobs[job]["steps"] if s.get("name") == f"Upload {language.title() if language == 'rust' else 'C++'} security evidence"]
            self.assertEqual(1, len(uploads))
            self.assertIn(f"ci-security-{language}-", uploads[0]["with"]["name"])
        tests_names = [s.get("name") for s in self.jobs["cpp-tests"]["steps"]]
        self.assertLess(tests_names.index("Verify ordinary unit test completeness"), tests_names.index("Test all C++ units"))
        upload = next(s for s in self.jobs["cpp"]["steps"] if s.get("name") == "Publish C++ unit test payload")
        self.assertIn("bin/x64/Debug/**", upload["with"]["path"])
        self.assertIn("!bin/x64/Debug/TestHostApp/**", upload["with"]["path"])
        self.assertNotIn("resources.pri", upload["with"]["path"])

    def test_failed_or_missing_native_receipts_are_uploaded_before_enforcement(self):
        steps = self.native["jobs"]["native-smoke"]["steps"]
        names = [s.get("name") for s in steps]
        for name in ("Scan FRE", "Scan Agents settings", "Scan FRE settings", "Scan Sidebar"):
            self.assertTrue(next(s for s in steps if s.get("name") == name)["continue-on-error"])
        for name in ("Record native CI results", "Upload native accessibility evidence", "Enforce native scan results"):
            self.assertEqual("always()", next(s for s in steps if s.get("name") == name)["if"])
        self.assertLess(names.index("Record native CI results"), names.index("Upload native accessibility evidence"))
        self.assertLess(names.index("Upload native accessibility evidence"), names.index("Enforce native scan results"))
        upload = next(s for s in steps if s.get("name") == "Upload native accessibility evidence")
        self.assertEqual("error", upload["with"]["if-no-files-found"])
        self.assertIn("ci-accessibility-native-", upload["with"]["name"])
        self.assertEqual("${{ github.workflow_sha }}", self.jobs["axe"]["with"]["trusted-sha"])

    def test_native_and_ordinary_ci_execution_actions_are_immutable(self):
        for job in [*self.jobs.values(), *self.native["jobs"].values()]:
            for step in job.get("steps", []):
                if "uses" in step:
                    self.assertRegex(step["uses"], r"@[0-9a-f]{40}$")

    def test_partial_consumer_reruns_use_actual_payload_producer_attempt(self):
        self.assertEqual("${{ github.run_attempt }}", self.jobs["cpp"]["outputs"]["payload-attempt"])
        steps = self.jobs["cpp-tests"]["steps"]
        download = next(s for s in steps if s.get("name") == "Download original build unit payload")
        self.assertEqual("ci-cpp-units-${{ github.run_id }}-${{ needs.cpp.outputs.payload-attempt }}",
                         download["with"]["name"])
        self.assertEqual("${{ needs.cpp.outputs.payload-attempt }}", self.jobs["axe"]["with"]["payload-attempt"])
        native = self.native["jobs"]["native-smoke"]["steps"]
        fetch = next(s for s in native if s.get("name") == "Download original build TestHost payload")
        self.assertEqual("ci-accessibility-testhost-${{ github.run_id }}-${{ inputs.payload-attempt }}",
                         fetch["with"]["name"])
        self.assertTrue(fetch["uses"].startswith("actions/download-artifact@"))
        # Native result receipts still identify the actual native execution,
        # not the older build attempt used solely for payload transport.
        self.assertEqual("${{ github.run_attempt }}", self.native["env"]["CI_RUN_ATTEMPT"])
        current_attempt, retained_producer = 2, 1
        self.assertNotEqual(current_attempt, retained_producer)
        name = download["with"]["name"].replace("${{ github.run_id }}", "91").replace(
            "${{ needs.cpp.outputs.payload-attempt }}", str(retained_producer))
        self.assertEqual("ci-cpp-units-91-1", name)
        name = fetch["with"]["name"].replace("${{ github.run_id }}", "91").replace(
            "${{ inputs.payload-attempt }}", str(retained_producer))
        self.assertEqual("ci-accessibility-testhost-91-1", name)
        upload = next(s for s in native if s.get("name") == "Upload native accessibility evidence")
        self.assertEqual("ci-accessibility-native-${{ github.run_id }}-${{ github.run_attempt }}",
                         upload["with"]["name"])

    def test_all_paths_trigger_ci_without_changing_accessibility_relevance(self):
        patterns = (
            ".github/**", "**/.github/**", "**/AGENTS.md", "**/CLAUDE.md", "**/GEMINI.md",
            "**/copilot-instructions.md", "**/SKILL.md", "**/*.instructions.md",
            "**/*.agent.md", "**/.mcp.json", "**/.claude/**", "**/.copilot/**",
            "**/.agents/**", "**/.gemini/**",
        )
        self.assertNotIn("paths", self.ci[True]["pull_request"])
        self.assertNotIn("paths-ignore", self.ci[True]["pull_request"])
        # Instruction-only changes classified for review must be able to start
        # its authoritative CI prerequisite, at both root and nested paths.
        examples = [pattern.removeprefix("**/").replace("**", "nested/file").replace("*", "review")
                    for pattern in patterns]
        examples += ["nested/" + path for path in examples]
        classifier = (ROOT / "build/scripts/ci-accessibility-scope.mjs").as_uri()
        classified = json.loads(subprocess.check_output(
            ["node", "--input-type=module", "-e",
             f"import {{ relevantPath }} from {json.dumps(classifier)}; "
             "console.log(JSON.stringify(JSON.parse(process.argv[1]).map(relevantPath)));",
             json.dumps(examples)], text=True))
        self.assertEqual([True] * len(examples), classified)

    def test_domain_procedure_delegates_execution_but_retains_evidence_and_repairs(self):
        skill = (ROOT / ".github/skills/accessibility-review/SKILL.md").read_text(encoding="utf-8")
        agent = (ROOT / ".github/agents/accessibility.agent.md").read_text(encoding="utf-8")
        # Execution belongs to the caller, not an alternate hosted/local procedure.
        self.assertIn("owns execution, tools, paths, provisioning", skill)
        self.assertNotIn("## Validation", skill)
        self.assertNotIn("```powershell", skill)
        self.assertNotIn("Generated Files/", skill + agent)
        for domain in ("## Localization", "## Axe.Windows and runtime checks", "## Findings"):
            self.assertIn(domain, skill)
        for fact in ("native Windows UI", "interactive", "not a XAML/C++ source linter",
                     "Source inspection", "Narrator", "200%", "AXSTATIC001-remove-raw-view",
                     "SKIPPED", "BLOCKED", "No result"):
            self.assertIn(fact, skill)
        self.assertIn("caller-authorized", agent)
        workflow = (ROOT / ".github/workflows/ghaw-pr-accessibility.md").read_text(encoding="utf-8")
        self.assertIn("post-fix", workflow)
        self.assertIn("one", workflow)

    def test_compiled_worker_reuses_native_security_ci_queue_and_publication_admission(self):
        def lock(name):
            return yaml.safe_load((ROOT / f".github/workflows/{name}.lock.yml").read_text(encoding="utf-8"))
        security, accessibility = lock("ghaw-pr-security"), lock("ghaw-pr-accessibility")
        for key in ("cancel-in-progress", "queue"):
            self.assertEqual(security["concurrency"][key], accessibility["concurrency"][key])
        self.assertFalse(accessibility["concurrency"]["cancel-in-progress"])
        self.assertEqual("max", accessibility["concurrency"]["queue"])
        self.assertEqual("PR CI-${{ fromJSON(github.event.inputs.pull_request).number }}",
                         accessibility["concurrency"]["group"])
        jobs = accessibility["jobs"]
        gate = jobs["publication-admission"]
        self.assertIn("agent", gate["needs"])
        checkout = next(step for step in gate["steps"] if step.get("uses", "").startswith("actions/checkout@"))
        self.assertEqual("${{ github.workflow_sha }}", checkout["with"]["ref"])
        boundary = next(step for step in gate["steps"]
                        if step.get("name", "").startswith("Recheck CI freshness at publication boundary"))
        script = boundary["run"]
        self.assertIn("verifyCiSecurity({", script)
        self.assertIn('producerJob: "native / Native accessibility / Native Axe.Windows smoke"', script)
        self.assertEqual("${{ github.event.inputs.ci_run_attempt }}", boundary["env"]["CI_RUN_ATTEMPT"])
        self.assertIn("publication-admission", jobs["safe_outputs"]["needs"])
        self.assertIn("needs.publication-admission.result == 'success'", jobs["safe_outputs"]["if"])

    def test_skipped_triage_does_not_block_successful_deep_publication_or_checkpoint(self):
        worker = yaml.safe_load((ROOT / ".github/workflows/ghaw-pr-accessibility.lock.yml").read_text(encoding="utf-8"))
        jobs = worker["jobs"]
        gate = jobs["publication-admission"]
        # A cached Related route can yield a successful Deep job with skipped Triage
        # upstream. Every downstream job on that path must override implicit success().
        self.assertEqual("agent", gate["needs"])
        self.assertEqual("needs.agent.result == 'success' && !cancelled()", gate.get("if", "").strip())
        safe_outputs = jobs["safe_outputs"]["if"]
        self.assertIn("!cancelled()", safe_outputs)
        self.assertIn("needs.detection.result == 'success'", safe_outputs)
        self.assertIn("needs.agent.result == 'success'", safe_outputs)
        checkpoint = jobs["checkpoints"]["if"]
        self.assertIn("!cancelled()", checkpoint)
        self.assertIn("(needs.triage.result == 'success' || needs.safe_outputs.result == 'success')", checkpoint)
        self.assertEqual("${{ needs.triage.result == 'success' }}",
                         jobs["checkpoints"]["steps"][-1]["env"]["PUBLISH_TRIAGE"])

    def test_failed_accessibility_push_cannot_checkpoint_a_deep_review(self):
        worker = yaml.safe_load((ROOT / ".github/workflows/ghaw-pr-accessibility.lock.yml").read_text(encoding="utf-8"))
        jobs = worker["jobs"]
        self.assertNotIn("checkpoints", jobs["safe_outputs"]["needs"])
        checkpoint = jobs["checkpoints"]
        self.assertIn("safe_outputs", checkpoint["needs"])
        publish = checkpoint["steps"][-1]
        self.assertEqual("${{ needs.safe_outputs.result == 'success' }}", publish["env"]["PUBLISH_DEEP"])
        self.assertEqual("${{ needs.safe_outputs.outputs.push_commit_sha }}", publish["env"]["PUSHED_SHA"])
        script = publish["with"]["script"]
        self.assertIn("PUBLISH_DEEP === 'true' && (PUSH_REQUESTED !== 'true' || pushDelivered)", script)
        self.assertIn("pr.head.sha !== liveHead", script)

    def test_compiled_worker_routes_cached_triage_when_deep_review_is_still_needed(self):
        workflows = ROOT / ".github/workflows"
        worker, triage = (yaml.safe_load((workflows / f"{name}.lock.yml").read_text(encoding="utf-8"))
                          for name in ("ghaw-pr-accessibility", "ghaw-pr-accessibility-triage"))
        jobs = worker["jobs"]
        self.assertIn("needs.admission.outputs.triage_mode != 'skip'", jobs["triage"]["if"])
        self.assertIn("needs.admission.outputs.triage_mode == 'skip'", jobs["triage-route"]["if"])
        self.assertIn("needs.triage.result == 'success'", jobs["triage-route"]["if"])
        self.assertIn("!cancelled()", jobs["agent"]["if"])
        self.assertIn("needs.admission.outputs.mode != 'skip'", jobs["agent"]["if"])
        for field in ("review_mode", "review_base_sha", "prior_comment_id"):
            self.assertIn(field, jobs["triage"]["with"])
            self.assertIn(field, triage[True]["workflow_call"]["inputs"])


if __name__ == "__main__":
    unittest.main()
