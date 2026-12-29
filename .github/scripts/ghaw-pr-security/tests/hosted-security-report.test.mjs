import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { mkdirSync, mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync } from 'node:fs';
import { join, resolve } from 'node:path';
import { test } from 'node:test';
import { finalize, validateHostedReport } from '../hosted-security-report.mjs';
import { createReportTemplate, SECURITY_NOOP_MESSAGE } from '../security-review.mjs';

const digest = value => createHash('sha256').update(value).digest('hex');
const environment = {
  PR_NUMBER: '27', EXPECTED_HEAD_SHA: 'a'.repeat(40),
  EXPECTED_BASE_SHA: 'b'.repeat(40), COMPARISON_BASE_SHA: 'c'.repeat(40),
  CI_RUN_ID: '398', CI_RUN_ATTEMPT: '1',
};
const scope = {
  version: 1, mode: 'guide', repositoryRelation: 'same-repo', applicable: true,
  prNumber: 27, baseSha: environment.COMPARISON_BASE_SHA, headSha: environment.EXPECTED_HEAD_SHA,
  observedBaseSha: environment.EXPECTED_BASE_SHA, scopeSha256: 'd'.repeat(64),
  changedFiles: [{ status: 'M', path: 'docs/example.md' }],
};
const warnings = JSON.stringify({
  version: 1, ci: { runId: '398', runAttempt: 1, headSha: scope.headSha }, findings: [],
});
const report = {
  ...createReportTemplate(scope), summary: 'No source findings.',
  summaryMarkdown: 'No source findings. Native warning review complete.',
  ciWarningDispositionsSha256: digest(warnings),
};

test('hosted guidance rejects repair artifacts and approval claims before publication', () => {
  for (const [input, nativeScope] of [
    [report, { ...scope, mode: 'repair' }],
    [{ ...report, patch: [{}] }, scope],
    [{ ...report, findings: [{ fixDisposition: { state: 'proposed' } }] }, scope],
    [{ ...report, review: { status: 'source-pass' } }, scope],
    [{ ...report, summaryMarkdown: 'Unbound {{commit: token' }, scope],
  ]) assert.throws(() => validateHostedReport(input, nativeScope), /guidance|commit placeholders/);
});

test('native handoff requires current identity, exact driver completion and CI digest, and emits no patch', t => {
  const directory = mkdtempSync(resolve('security-handoff-test-'));
  t.after(() => rmSync(directory, { recursive: true, force: true }));
  const [scopeFile, reportFile, warningsFile, completionFile, queuedFile, output] =
    ['scope.json', 'report.json', 'warnings.json', 'completion.json', 'queued.json', 'output']
      .map(name => join(directory, name));
  const reportBytes = JSON.stringify(report);
  const completion = {
    version: 1, headSha: scope.headSha, scopeSha256: scope.scopeSha256, reportSha256: digest(reportBytes),
  };
  mkdirSync(output);
  writeFileSync(scopeFile, JSON.stringify(scope));
  writeFileSync(reportFile, reportBytes);
  writeFileSync(warningsFile, warnings);
  writeFileSync(queuedFile, JSON.stringify({ items: [{ type: 'noop', message: SECURITY_NOOP_MESSAGE }] }));
  const run = (env = environment) => finalize(scopeFile, reportFile, warningsFile, completionFile, queuedFile, output, env);
  writeFileSync(completionFile, JSON.stringify({ ...completion, reportSha256: '0'.repeat(64) }));
  assert.throws(() => run(), /completion does not match/);
  writeFileSync(completionFile, JSON.stringify(completion));
  assert.throws(() => run({ ...environment, EXPECTED_HEAD_SHA: 'e'.repeat(40) }), /report identity/);
  assert.throws(() => run({ ...environment, CI_RUN_ATTEMPT: '2' }), /CI warning proposal identity/);
  assert.deepEqual(readdirSync(output), []);

  run();
  assert.deepEqual(readdirSync(output).sort(), [
    'security-ci-warning-dispositions.json', 'security-findings.validated.json', 'security-scope.validated.json',
    'security-status.txt', 'security-summary.md',
  ]);
  assert.deepEqual(JSON.parse(readFileSync(join(output, 'security-findings.validated.json'))), report);
  assert.equal(readFileSync(join(output, 'security-summary.md'), 'utf8'), report.summaryMarkdown);
});

test('hosted Security workflow retains report publication but wires no source mutation', () => {
  const read = path => readFileSync(new URL(`../../../workflows/${path}`, import.meta.url), 'utf8');
  for (const path of ['ghaw-pr-security.md', 'ghaw-pr-security.lock.yml', 'ghaw-pr-security-controller.yml',
    'shared/ghaw-pr-security-tools.md']) {
    assert.doesNotMatch(read(path), /contents:\s*write|write[-_]security[-_]repair|stage-repair|git apply|commit-repairs|push --force-with-lease|security-repair\.patch/);
  }
  const controller = read('ghaw-pr-security-controller.yml');
  assert.match(controller, /<!-- ghaw-pr-security -->/);
  assert.match(controller, /<!-- review-state: complete -->/);
  assert.match(controller, /publishReviewThreads/);
  assert.match(controller, /issues\.updateComment/);
});
