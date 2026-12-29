"""Compiled producer/consumer contracts for retained jobs on partial reruns.

These simulate artifact naming/lifecycle, not GitHub-hosted rerun execution.
"""
import json
from pathlib import Path
import shutil
import subprocess
import unittest

import yaml

ROOT = Path(__file__).parents[4]


def workflow(name):
    return yaml.safe_load(
        (ROOT / f".github/workflows/{name}.lock.yml").read_text(encoding="utf-8"))


def expand(template, attempt):
    return template.replace("${{ github.run_id }}", "12345").replace(
        "${{ github.run_attempt }}", str(attempt))


def step_named(job, name):
    return next(step for step in job["steps"] if step.get("name") == name)


def source(name):
    text = (ROOT / f".github/workflows/{name}.md").read_text(encoding="utf-8")
    return yaml.safe_load(text.split("---", 2)[1])


class ActualOutputSourceTests(unittest.TestCase):
    def test_triage_is_callable_only_from_the_pr_workflow(self):
        workflows = ROOT / ".github/workflows"
        callee = "ghaw-pr-accessibility-triage"
        uses = f"./.github/workflows/{callee}.lock.yml"
        # BaseLoader keeps the Actions key `on` as a string.
        compiled = yaml.load((workflows / f"{callee}.lock.yml").read_text(
            encoding="utf-8"), Loader=yaml.BaseLoader)
        self.assertEqual({"workflow_call"}, set(compiled["on"]))
        for suffix in (".md", ".lock.yml"):
            self.assertEqual(
                [f"ghaw-pr-accessibility{suffix}"],
                [file.name for file in workflows.glob(f"*{suffix}")
                 if f"uses: {uses}" in file.read_text(encoding="utf-8")],
            )

    def test_handoff_runs_from_trusted_workflow_code_in_both_stages(self):
        helper = ".github/scripts/ghaw-pr-accessibility/accessibility_handoff.py"
        deep = source("ghaw-pr-accessibility")
        prepare = step_named(deep, "Prepare trusted accessibility evidence")["run"]
        self.assertLess(prepare.index(f'git show "$WORKFLOW_SHA:{helper}"'),
                        prepare.index('worktree add --detach'))
        self.assertIn(f"python3 {helper} context",
                      step_named(deep, "Read existing PR review context")["run"])
        route = deep["jobs"]["triage-route"]["steps"]
        self.assertEqual("${{ github.workflow_sha }}", route[0]["with"]["ref"])
        self.assertIn(f"python3 {helper} triage",
                      next(step["run"] for step in route if step.get("id") == "delivered"))
        triage = source("ghaw-pr-accessibility-triage")
        self.assertEqual("${{ github.workflow_sha }}", triage["checkout"]["ref"])
        self.assertIn(f'cp {helper} "$RUNNER_TEMP/gh-aw/accessibility-trusted/"',
                      step_named(triage, "Prepare run directory")["run"])

    @unittest.skipUnless(shutil.which("node"), "Node required for checkpoint publication")
    def test_checkpoint_publisher_separates_route_range_and_validated_findings(self):
        jobs = workflow("ghaw-pr-accessibility")["jobs"]
        job = jobs["checkpoints"]
        script = step_named(job, "Upsert current accessibility checkpoints after publication")["with"]["script"]
        route_script = next(step for step in jobs["triage-route"]["steps"]
                            if step.get("id") == "route")["with"]["script"]
        harness = r"""
const assert = require('node:assert/strict');
const AsyncFunction = Object.getPrototypeOf(async function () {}).constructor;
const [publisher, routeScript] = JSON.parse(require('node:fs').readFileSync(0, 'utf8'));
const publish = new AsyncFunction('github', 'context', 'process', 'core', 'require', publisher);
const route = new AsyncFunction('github', 'context', 'process', 'core', routeScript);
const head = 'a'.repeat(40), base = 'b'.repeat(40);
const env = { GITHUB_WORKSPACE: process.cwd(), GITHUB_RUN_ID: '123', GITHUB_RUN_ATTEMPT: '1',
  EXPECTED_HEAD_SHA: head, EXPECTED_BASE_SHA: base,
  COMPARISON_BASE_SHA: base, PR_NUMBER: '17', PUBLISH_TRIAGE: 'true', PUBLISH_DEEP: 'true',
  TRIAGE_ROUTE: 'Related', TRIAGE_MODE: 'delta', DEEP_MODE: 'full' };
const context = { repo: { owner: 'org', repo: 'repo' }, serverUrl: 'https://example.org', runId: 123 };
const writes = [], reviews = [], updates = [];
const github = { paginate: async method => {
    if (method === 'files') return [{ filename: 'Tab.cpp', patch: '@@ -1 +1 @@\n+text' }];
    if (method === 'associated') return [{ ...reviews[0].comments[0], id: 11,
      pull_request_review_id: 10, user: { login: 'github-actions[bot]' } }];
    return [];
  },
  rest: { issues: { createComment: async request => writes.push(request.body) },
    pulls: { get: async () => ({ data: { state: 'open', head: { sha: head }, base: { sha: base } } }),
      listFiles: 'files', listCommentsForReview: 'associated',
      createReview: async request => {
        reviews.push(request);
        return { data: { id: 10, state: 'COMMENTED', commit_id: head } };
      },
      updateReview: async request => updates.push(request) } } };
const files = { 'checkpoint/triage/triage.md': '# None\n\nNo relevant delta.',
  'checkpoint/deep/deep-summary.md': 'No findings. @example', 'checkpoint/deep/final.json': '{"findings":[]}' };
const run = () => publish(github, context, { env }, {}, name => name === 'node:fs'
  ? { lstatSync: () => ({ isFile: () => true, size: 100 }), readFileSync: path => files[path] } : require(name));
(async () => {
  await run();
  const [triage, deep] = writes;
  const header = `<!-- reviewed-head: ${head} -->\n<!-- comparison-base: ${base} -->\n<!-- review-state: complete -->\n<!-- gh-aw-review-run: 123:1 -->`;
  assert.ok(triage.startsWith(`<!-- ghaw-accessibility-triage -->\n${header}\n<!-- accessibility-route: Related -->\n\n## Accessibility · Triage\n\n**Related`));
  const retainedRoute = async (mode, body) => {
    let output;
    await route({ rest: { issues: { getComment: async () => ({ data: {
      body, issue_url: 'https://example.org/repos/org/repo/issues/17',
      user: { login: 'github-actions[bot]' },
    } }) } } }, context, { env: { MODE: mode, PRIOR_COMMENT_ID: '99',
      REVIEW_BASE: head, PR_BASE: base, PR_NUMBER: '17', DELIVERED_ROUTE: mode === 'delta' ? 'None' : '' } },
    { setOutput: (key, value) => { assert.equal(key, 'route'); output = value; } });
    return output;
  };
  for (const mode of ['delta', 'skip']) {
    assert.equal(await retainedRoute(mode, triage), 'Related');
    assert.equal(await retainedRoute(mode, triage.replace('<!-- gh-aw-review-run: 123:1 -->\n', '')), 'Related');
    await assert.rejects(() => retainedRoute(mode, triage.replace('123:1', '123:0')), /valid verdict/);
    await assert.rejects(() => retainedRoute(mode, triage.replace('accessibility-route: Related', 'accessibility-route: Unknown')), /valid verdict/);
    await assert.rejects(() => retainedRoute(mode, triage.replace(`reviewed-head: ${head}`, `reviewed-head: ${base}`)), /no longer matches/);
  }
  assert.match(triage, /Coverage: Delta · \[workflow run\]\(https:\/\/example.org\/org\/repo\/actions\/runs\/123\)\n\n<details>[^]*# None[^]*<\/details>$/);
  assert.ok(deep.startsWith(`<!-- ghaw-pr-accessibility -->\n${header}\n\n## Accessibility · Deep review\n\n**No source findings.`));
  assert.match(deep, /Coverage: Full[^]*<details>[^]*&#64;example[^]*<\/details>$/);
  env.PUBLISH_TRIAGE = 'false';
  env.DEEP_MODE = 'delta';
  files['checkpoint/deep/deep-summary.md'] = 'Earlier HIGH still open: restore focus.';
  await run();
  assert.match(writes[2], /No source findings in this delta[^]*prior findings[^]*Coverage: Delta[^]*Earlier HIGH still open: restore focus\./);
  assert.doesNotMatch(writes[2], /<details>/);
  files['checkpoint/deep/final.json'] = JSON.stringify({ findings: [
    { stable_id: 'focus', file: 'Tab.cpp', line: 1, severity: 'HIGH', disposition: 'remaining' }] });
  files['checkpoint/deep/deep-summary.md'] = 'Focus lost\n```gh-aw-review-threads\n' + JSON.stringify([
    { id: 'focus', path: 'Tab.cpp', line: 1, side: 'RIGHT', severity: 'HIGH', message: 'Restore focus.' }]) + '\n```';
  await run();
  assert.match(writes[3], /\*\*Review findings and next steps: 1 HIGH in this delta\.\*\*[^]*Focus lost/);
  assert.ok(writes[3].startsWith(`<!-- ghaw-pr-accessibility -->\n${header}\n`));
  assert.match(writes[3], /#pullrequestreview-10/);
  assert.doesNotMatch(writes[3], /gh-aw-review-threads/);
  assert.equal(reviews.length, 1);
  assert.equal(reviews[0].event, 'COMMENT');
  assert.equal(reviews[0].commit_id, head);
  assert.equal(reviews[0].comments.length, 1);
  assert.match(updates[0].body, /focus.*#discussion_r11/);
  env.PUBLISH_DEEP = 'false';
  await run();
  assert.equal(writes.length, 4);
  env.PUBLISH_DEEP = 'true';
  env.EXPECTED_HEAD_SHA = 'c'.repeat(40);
  await assert.rejects(run, /PR changed/);
  env.EXPECTED_HEAD_SHA = head;
  files['checkpoint/deep/final.json'] = '{}';
  await assert.rejects(run, /Missing accessibility findings/);
  assert.equal(writes.length, 4);
})().catch(error => { console.error(error); process.exitCode = 1; });
"""
        subprocess.run(["node", "-e", harness], input=json.dumps([script, route_script]),
                       cwd=ROOT, encoding="utf-8", check=True)

    def test_only_successfully_delivered_markdown_is_displayed_verbatim(self):
        jobs = workflow("ghaw-pr-accessibility")["jobs"]
        self.assertEqual(["triage"], [key for key, job in jobs.items() if "uses" in job])
        triage = workflow("ghaw-pr-accessibility-triage")["jobs"]["agent"]
        for job, display_name, filename, later_step in (
            (triage, "Display delivered triage", "triage.md",
             "Preserve original triage even when invalid"),
            (jobs["agent"], "Display delivered deep review", "deep-summary.md",
             "Check findings and immutable report policy"),
        ):
            with self.subTest(filename=filename):
                steps = job["steps"]
                check = next(step for step in steps if step.get("id") == "actual-output")
                display = step_named(job, display_name)
                # Display requires successful delivery, not a successful diagnostic or downstream job.
                self.assertEqual("always() && steps.actual-output.outcome == 'success'", display["if"])
                stage = "Triage" if filename == "triage.md" else "Deep review"
                self.assertTrue(display["run"].startswith(f"printf '## Accessibility · {stage}\\n\\n**"))
                self.assertTrue(display["run"].rstrip().endswith(
                    f'cat "Generated Files/$ACCESSIBILITY_RUN/{filename}" >> "$GITHUB_STEP_SUMMARY"'))
                self.assertLess(steps.index(check), steps.index(display))
                self.assertLess(steps.index(display), steps.index(step_named(job, later_step)))

    def test_stages_disable_existing_native_harness_retry(self):
        for name in ("ghaw-pr-accessibility-triage", "ghaw-pr-accessibility"):
            self.assertEqual("0", source(name)["env"]["GH_AW_HARNESS_MAX_RETRIES"])

    def test_all_stages_validate_actual_files_even_after_crash_before_upload(self):
        for name, stage in (("ghaw-pr-accessibility-triage", "triage"),
                            ("ghaw-pr-accessibility", "deep")):
            with self.subTest(stage=stage):
                steps = source(name)["post-steps"]
                check = next(step for step in steps if step.get("id") == "actual-output")
                upload = next(step for step in steps if "upload-artifact@" in step.get("uses", ""))
                self.assertEqual("always()", check["if"])
                self.assertIn(f'accessibility_handoff.py" {stage}', check["run"])
                self.assertIn('--producer-outcome "$PRODUCER_OUTCOME"', check["run"])
                self.assertIn('--safe-outputs "$GH_AW_SAFE_OUTPUTS"', check["run"])
                self.assertEqual("${{ steps.agentic_execution.outcome }}", check["env"]["PRODUCER_OUTCOME"])
                self.assertLess(steps.index(check), steps.index(upload))
                self.assertEqual("always()", upload["if"])
                self.assertNotIn("-producer.txt", upload["with"]["path"])

    def test_reuses_native_zip_and_incomplete_machinery_without_custom_archiving(self):
        for name in ("ghaw-pr-accessibility-triage", "ghaw-pr-accessibility"):
            job = workflow(name)["jobs"]["agent"]
            steps = job["steps"]
            native = step_named(job, "Upload agent artifacts")
            fallback = step_named(job, "Upload agent output fallback artifact")
            self.assertEqual("always()", native["if"])
            self.assertTrue(native["continue-on-error"])
            self.assertIn("sandbox/agent/logs/", native["with"]["path"])
            self.assertIn("agent-stdio.log", native["with"]["path"])
            self.assertIn("agent_output.json", fallback["with"]["path"])
            self.assertNotIn("final.json", fallback["with"]["path"])
            copier = step_named(job, "Copy Copilot session state files to logs")
            redactor = step_named(job, "Redact secrets in logs")
            self.assertLess(steps.index(copier), steps.index(redactor))
            self.assertLess(steps.index(redactor), steps.index(native))
            for step in source(name)["post-steps"]:
                self.assertNotIn("zipfile", step.get("run", ""))
                self.assertNotIn("Compress-Archive", step.get("run", ""))
                if "upload-artifact@" in step.get("uses", ""):
                    self.assertNotIn("session-state", step["with"]["path"])
                    self.assertNotIn("agent-stdio", step["with"]["path"])


class PartialRerunTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.main = workflow("ghaw-pr-accessibility")["jobs"]
        cls.triage = workflow("ghaw-pr-accessibility-triage")["jobs"]["agent"]

    def test_retained_attempt_one_triage_is_downloaded_by_attempt_two_consumers(self):
        producer = step_named(self.triage, "Preserve original triage even when invalid")
        stored_name = expand(producer["with"]["name"], 1)
        consumers = (
            next(step for step in self.main["triage-route"]["steps"]
                 if "download-artifact@" in step.get("uses", "")),
            step_named(self.main["agent"], "Download original triage"),
        )
        for consumer in consumers:
            with self.subTest(consumer=consumer):
                self.assertEqual(stored_name, expand(consumer["with"]["name"], 2))
                # Domain working directories remain attempt-specific.
                self.assertIn("${{ github.run_attempt }}", consumer["with"]["path"])

    def test_rerun_replaces_stage_artifact_even_after_incomplete_production(self):
        for job, upload_name in (
            (self.triage, "Preserve original triage even when invalid"),
            (self.main["agent"], "Upload deep review evidence even when incomplete"),
        ):
            upload = step_named(job, upload_name)
            check = next(step for step in job["steps"] if step.get("id") == "actual-output")
            with self.subTest(upload=upload_name):
                self.assertIn("always()", upload["if"])
                self.assertTrue(upload["with"]["overwrite"])
                self.assertLess(job["steps"].index(check), job["steps"].index(upload))
                # Same run/stage key is replaced, not a guessed attempt-2 key.
                artifacts = {expand(upload["with"]["name"], 1): {"attempt": 1, "report": "old"}}
                artifacts[expand(upload["with"]["name"], 2)] = {"attempt": 2}
                self.assertEqual([{"attempt": 2}], list(artifacts.values()))
                # The replacement has no stale completed report from attempt one.
                self.assertNotIn("report", next(iter(artifacts.values())))

if __name__ == "__main__":
    unittest.main()
