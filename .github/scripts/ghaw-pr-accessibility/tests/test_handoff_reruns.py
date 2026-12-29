"""Verify one source reviewer, retained deltas and exact-head report delivery."""
import json
from pathlib import Path
import subprocess
import unittest

import yaml

ROOT = Path(__file__).parents[4]
WORKFLOWS = ROOT / ".github/workflows"


def step_named(job, name):
    return next(s for s in job["steps"] if s.get("name") == name)


class RoutingAndHandoffTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.jobs = yaml.safe_load(
            (WORKFLOWS / "ghaw-pr-accessibility.lock.yml").read_text(encoding="utf-8"))["jobs"]

    def test_existing_smoke_selector_does_not_skip_unscanned_source(self):
        harness = r"""
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { relevantPath, accessibilityReviewPath } from './build/scripts/ci-accessibility-scope.mjs';
import { decideReview } from './.github/scripts/shared/incremental-review.mjs';
const cwd = mkdtempSync(join(tmpdir(), 'a11y-routes-'));
const git = (...args) => execFileSync('git', ['-c', 'commit.gpgsign=false', ...args], { cwd, encoding: 'utf8' }).trim();
try {
  git('init', '-q'); git('config', 'user.email', 'test@example.invalid'); git('config', 'user.name', 'Test');
  const commit = (file, body) => {
    mkdirSync(join(cwd, file, '..'), { recursive: true });
    writeFileSync(join(cwd, file), body);
    git('add', '--', file); git('commit', '-qm', 'Fixture'); return git('rev-parse', 'HEAD');
  };
  const workflow = 'ghaw-pr-accessibility';
  const host = 'src/host/AccessibilityNotifier.cpp';
  assert.equal(relevantPath(host), false);
  assert.equal(accessibilityReviewPath(host), true);
  assert.equal(accessibilityReviewPath('src/cascadia/TerminalApp/CommandPalette.cpp'), true);
  assert.equal(accessibilityReviewPath('CODE_OF_CONDUCT.md'), false);
  const base = commit('doc/design.md', 'original\n');
  const reviewed = commit(host, 'initial event\n');
  const docs = commit('doc/design.md', 'prose only\n');
  const uncertain = commit(host, 'changed event\n');
  const checkpoint = head => ({ id: 8, body: `<!-- ${workflow} -->\n<!-- reviewed-head: ${head} -->\n` +
    `<!-- comparison-base: ${base} -->\n<!-- review-state: complete -->\n\nEarlier unresolved focus finding.` });
  const plan = (head, comment) => decideReview({ workflow, cwd, base, head, comment, inScope: accessibilityReviewPath });
  assert.equal(plan(uncertain).mode, 'full');
  assert.deepEqual(plan(docs, checkpoint(reviewed)), {
    mode: 'skip', review_base_sha: reviewed, prior_comment_id: '8',
  });
  assert.equal(plan(uncertain, checkpoint(reviewed)).mode, 'delta');
  git('mv', host, 'doc/archived-note.md'); git('commit', '-qm', 'Moved source');
  const moved = git('rev-parse', 'HEAD');
  assert.equal(plan(moved, checkpoint(uncertain)).mode, 'delta');
  git('mv', 'doc/archived-note.md', host); git('commit', '-qm', 'Moved back');
  assert.equal(plan(git('rev-parse', 'HEAD'), checkpoint(moved)).mode, 'delta');
  assert.equal(plan(uncertain, checkpoint('f'.repeat(40))).mode, 'full');
} finally { rmSync(cwd, { recursive: true, force: true }); }
"""
        subprocess.run(["node", "--input-type=module", "-e", harness], cwd=ROOT, check=True)

    def test_checkpoint_publisher_retains_delta_context_and_rejects_stale_heads(self):
        script = self.jobs["checkpoints"]["steps"][-1]["with"]["script"]
        harness = r"""
const assert = require('node:assert/strict');
const fs = require('node:fs');
const head = 'a'.repeat(40), base = 'b'.repeat(40);
const workflow = 'ghaw-pr-accessibility';
const writes = [];
let current = head;
let previous = base;
let previousBase = base;
const env = { ...process.env, GITHUB_WORKSPACE: process.cwd(), GITHUB_RUN_ATTEMPT: '2', PR_NUMBER: '17',
  EXPECTED_HEAD_SHA: head, EXPECTED_BASE_SHA: base, COMPARISON_BASE_SHA: base, REVIEW_MODE: 'delta' };
const context = { repo: { owner: 'org', repo: 'repo' }, serverUrl: 'https://example.org', runId: 123 };
const github = { paginate: async method => method(), rest: {
  issues: {
    listComments: async () => [{ id: 8, user: { login: 'github-actions[bot]' },
      body: `<!-- ${workflow} -->\n<!-- reviewed-head: ${previous} -->\n<!-- comparison-base: ${previousBase} -->\n` +
        '<!-- review-state: complete -->\n<!-- gh-aw-review-run: 123:1 -->\n' +
        '<!-- accessibility-previous-comment: 7 -->\n\nEarlier unresolved focus finding.' }],
    updateComment: async args => writes.push(args), createComment: async args => writes.push(args),
  },
  pulls: { get: async () => ({ data: { state: 'open', draft: false, head: { sha: current }, base: { sha: base } } }) },
} };
const files = {
  'checkpoint/deep/deep-summary.md': 'Earlier unresolved focus finding. No new source findings. Axe evidence unavailable.',
  'checkpoint/deep/final.json': '{"findings":[]}',
};
const fakeRequire = name => name !== 'node:fs' ? require(name) : {
  lstatSync: path => ({ size: files[path].length, isFile: () => true }),
  readFileSync: path => files[path],
};
const script = JSON.parse(fs.readFileSync(0, 'utf8'));
const run = () => new (Object.getPrototypeOf(async () => {}).constructor)(
  'github', 'context', 'core', 'process', 'require', script)(
  github, context, {}, { env }, fakeRequire);
(async () => {
  await run();
  assert.equal(writes.length, 1);
  assert.equal(writes[0].comment_id, undefined);
  assert.match(writes[0].body, /Coverage: Delta/);
  assert.match(writes[0].body, /Earlier unresolved focus finding.*Axe evidence unavailable/);
  assert.match(writes[0].body, /<!-- gh-aw-review-run: 123:2 -->/);
  assert.match(writes[0].body, /Previous Accessibility checkpoint.*issuecomment-8/);
  env.REVIEW_MODE = 'full';
  await run();
  assert.equal(writes[1].comment_id, undefined);
  assert.match(writes[1].body, /Coverage: Full/);
  assert.match(writes[1].body, /Previous Accessibility checkpoint.*issuecomment-8/);
  previous = head;
  await run();
  assert.equal(writes[2].comment_id, 8);
  assert.match(writes[2].body, /Previous Accessibility checkpoint.*issuecomment-7/);
  previousBase = 'd'.repeat(40);
  await run();
  assert.equal(writes[3].comment_id, undefined);
  assert.match(writes[3].body, /Previous Accessibility checkpoint.*issuecomment-8/);
  current = 'c'.repeat(40);
  await assert.rejects(run, /PR changed/);
  current = head;
  files['checkpoint/deep/final.json'] = '{}';
  await assert.rejects(run, /Missing accessibility findings/);
  assert.equal(writes.length, 4);
})().catch(error => { console.error(error); process.exitCode = 1; });
"""
        subprocess.run(["node", "-e", harness], input=json.dumps(script), encoding="utf-8", cwd=ROOT, check=True)

    def test_publication_revalidates_axe_only_when_the_validated_report_used_it(self):
        publication = self.jobs["publication-admission"]
        consumed = step_named(publication, "Read validated Accessibility report selection")
        uploaded = step_named(self.jobs["agent"], "Upload deep review evidence even when incomplete")
        self.assertEqual(uploaded["with"]["name"], consumed["with"]["name"])
        script = step_named(publication, "Recheck CI freshness at publication boundary")["with"]["script"]
        harness = r"""
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const root = fs.mkdtempSync(path.join(require('node:os').tmpdir(), 'a11y-publish-'));
const put = (relative, text) => {
  const file = path.join(root, relative);
  fs.mkdirSync(path.dirname(file), { recursive: true }); fs.writeFileSync(file, text);
};
const script = JSON.parse(fs.readFileSync(0, 'utf8'));
const run = new (Object.getPrototypeOf(async () => {}).constructor)('github', 'context', 'process', 'require', script);
const env = { GITHUB_WORKSPACE: root, RUNNER_TEMP: root, CI_RUN_ID: '4', CI_RUN_ATTEMPT: '1',
  NATIVE_ARTIFACT_ID: '23', EXPECTED_WORKFLOW_SHA: 'b'.repeat(40) };
const context = { payload: { inputs: { pull_request: JSON.stringify({ number: 17,
  head: { sha: 'a'.repeat(40), ref: 'topic' } }) } } };
global.admitted = true;
global.nativeReads = 0;
const receipt = 'accessibility-publication/native-checks.md';
put('.github/scripts/shared/pr-review-admission.mjs', 'export const admitSourceReview = () => global.admitted;');
put('.github/skills/pr-security/scripts/security-review.mjs',
  'export function verifyCiSecurity() { global.nativeReads++; return { artifacts: [{ id: 23 }] }; }');
(async () => {
  put(receipt, '# Native checks: None\n\nMissing optional Axe.\n');
  await run({}, context, { env }, require);
  assert.equal(global.nativeReads, 0);
  put(receipt, '# Native checks: Axe.Windows\n\nPrior CI scan used.\n');
  await run({}, context, { env }, require);
  assert.equal(global.nativeReads, 1);
  env.NATIVE_ARTIFACT_ID = '24';
  await assert.rejects(run({}, context, { env }, require), /artifact changed/);
  global.admitted = false;
  await assert.rejects(run({}, context, { env }, require), /requires current exact-head/);
})().catch(error => { console.error(error); process.exitCode = 1; })
  .finally(() => fs.rmSync(root, { recursive: true, force: true }));
"""
        subprocess.run(["node", "-e", harness], input=json.dumps(script), encoding="utf-8", cwd=ROOT, check=True)

    def test_only_complete_delivery_displays_original_markdown_and_survives_partial_rerun(self):
        agent = self.jobs["agent"]
        check = next(s for s in agent["steps"] if s.get("id") == "actual-output")
        display = step_named(agent, "Display delivered review")
        upload = step_named(agent, "Upload deep review evidence even when incomplete")
        download = next(s for s in self.jobs["checkpoints"]["steps"]
                        if s.get("uses", "").startswith("actions/download-artifact@"))
        self.assertEqual("always()", check["if"])
        self.assertEqual("always() && steps.actual-output.outcome == 'success'", display["if"])
        self.assertIn('cat "Generated Files/$ACCESSIBILITY_RUN/deep-summary.md"', display["run"])
        self.assertLess(agent["steps"].index(check), agent["steps"].index(display))
        self.assertTrue(upload["with"]["overwrite"])
        self.assertEqual(upload["with"]["name"], download["with"]["name"])
        self.assertNotIn("run_attempt", upload["with"]["name"])
        self.assertIn("run_attempt", upload["with"]["path"])
        self.assertIn("needs.safe_outputs.result == 'success'", self.jobs["checkpoints"]["if"])


if __name__ == "__main__":
    unittest.main()
