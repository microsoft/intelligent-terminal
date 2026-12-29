import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { spawnSync } from 'node:child_process';
import { createRequire } from 'node:module';
import { mkdirSync, mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync } from 'node:fs';
import { join, resolve } from 'node:path';
import { test } from 'node:test';
import { attestDetector, finalize, recordDetector, stageDetector, validateHostedReport, verifyPublicSecurityPull } from '../hosted-security-report.mjs';
import { createReportTemplate, SECURITY_NOOP_MESSAGE } from '../security-review.mjs';

const digest = value => createHash('sha256').update(value).digest('hex');
const environment = {
  PR_NUMBER: '27', EXPECTED_HEAD_SHA: 'a'.repeat(40),
  EXPECTED_BASE_SHA: 'b'.repeat(40), COMPARISON_BASE_SHA: 'c'.repeat(40),
  CI_RUN_ID: '398', CI_RUN_ATTEMPT: '1',
  GITHUB_REPOSITORY: 'owner/repo', GITHUB_RUN_ID: '123', GITHUB_RUN_ATTEMPT: '1',
  TRUSTED_SHA: 'e'.repeat(40), EXPECTED_WORKFLOW_SHA: 'e'.repeat(40), HEAD_REF: 'topic',
};
const scope = {
  version: 1, mode: 'guide', repositoryRelation: 'same-repo', applicable: true,
  prNumber: 27, baseSha: environment.COMPARISON_BASE_SHA, headSha: environment.EXPECTED_HEAD_SHA,
  observedBaseSha: environment.EXPECTED_BASE_SHA, scopeSha256: 'd'.repeat(64),
  changedFiles: [{ status: 'M', path: '.github/workflows/report-fixture.yml' }],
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

test('hosted guidance accepts a sourced permission recommendation, not a raw analyzer record', () => {
  const file = scope.changedFiles[0].path;
  const finding = {
    rule: 'report-job-permissions', severity: 'medium', confidence: 'high',
    category: 'workflow-security', file, startLine: 10, endLine: 10,
    observed: 'The fixture report job changes its explicit contents: read grant to read-all.',
    expected: 'Grant only the read permission needed to collect the report.',
    impact: 'The job receives read access to additional repository resources without a report requirement.',
    evidence: [{ kind: 'source-trace', reference: `${file}:10`,
      detail: 'Base grants contents: read; head uses read-all. The job still only reads a repository file.' }],
    proposedFix: 'Restore the job-level contents: read permission.',
    validation: 'Confirm the report fixture still collects the same output with contents: read.',
    fixDisposition: { state: 'advice-only', reason: 'The report owner decides whether to apply the recommendation.' },
  };
  const guidance = { ...report, summary: 'The report job can keep its narrower read grant.',
    summaryMarkdown: 'The report job only reads one repository file; retain `contents: read`.',
    findings: [finding] };
  const accepted = validateHostedReport(guidance, scope);
  assert.equal(accepted.blocking, false);
  assert.deepEqual(accepted.report.findings.map(({ id, ...entry }) => entry), [finding]);
  assert.equal(accepted.summary, guidance.summaryMarkdown);
  assert.throws(() => validateHostedReport({ ...guidance, findings: [{
    id: 'tool-warning-1', ruleId: 'broad-read-permissions', priority: 'medium',
    message: 'Broad permission declaration', file, startLine: 10,
  }] }, scope), /invalid classification/);
});

test('native handoff requires current identity, exact driver completion and CI digest, and emits no patch', t => {
  const directory = mkdtempSync(resolve('security-handoff-test-'));
  t.after(() => rmSync(directory, { recursive: true, force: true }));
  const [scopeFile, reportFile, warningsFile, completionFile, output] =
    ['scope.json', 'report.json', 'warnings.json', 'completion.json', 'output']
      .map(name => join(directory, name));
  const reportBytes = JSON.stringify(report);
  const completion = {
    version: 1, headSha: scope.headSha, scopeSha256: scope.scopeSha256, reportSha256: digest(reportBytes),
  };
  mkdirSync(output);
  writeFileSync(scopeFile, JSON.stringify(scope));
  writeFileSync(reportFile, reportBytes);
  writeFileSync(warningsFile, warnings);
  const run = (env = environment) => finalize(scopeFile, reportFile, warningsFile, completionFile, output, env);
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

test('public admission requires an affirmative visibility and the exact non-draft same-repository pull', () => {
  const repo = { visibility: 'public', full_name: environment.GITHUB_REPOSITORY, id: 1 };
  const pull = { state: 'open', draft: false, number: scope.prNumber,
    head: { repo, sha: scope.headSha, ref: environment.HEAD_REF }, base: { repo, sha: scope.observedBaseSha } };
  const verify = (repository, pr) => verifyPublicSecurityPull(environment,
    path => path === '' ? repository : pr);
  verify(repo, pull);
  for (const visibility of ['private', 'internal', undefined]) {
    assert.throws(() => verify({ ...repo, visibility }, pull), /public same-repository/);
  }
  for (const pr of [{ ...pull, draft: true }, { ...pull, draft: undefined },
    { ...pull, head: { ...pull.head, repo: { ...repo, id: 2 } } },
    { ...pull, base: { ...pull.base, sha: scope.headSha } }]) {
    assert.throws(() => verify(repo, pr), /public same-repository/);
  }
});

test('host detector receipt binds exact mounted report, original execution, clean verdict and native conclusion', t => {
  const root = mkdtempSync(resolve('security-detector-test-'));
  t.after(() => rmSync(root, { recursive: true, force: true }));
  const inputs = join(root, 'inputs');
  mkdirSync(inputs);
  const [checkpoint, result, receipt, proof, reportFile, scopeFile] =
    ['checkpoint', 'verdict', 'receipt', 'proof', 'security-findings.validated.json', 'security-scope.validated.json']
      .map(name => join(root, name));
  const bytes = JSON.stringify(report) + '\n';
  writeFileSync(reportFile, bytes);
  writeFileSync(scopeFile, JSON.stringify({ ...scope, mode: 'repair' }));
  assert.throws(() => stageDetector(root, inputs, checkpoint, environment), /only/);
  writeFileSync(scopeFile, JSON.stringify(scope));
  const patch = join(inputs, 'aw-fixture.patch');
  writeFileSync(patch, 'not a supported Security detector input');
  assert.throws(() => stageDetector(root, inputs, checkpoint, environment), /patch inputs/);
  rmSync(patch);
  stageDetector(root, inputs, checkpoint, environment);
  const staged = join(inputs, 'comment-memory', 'security-report.md');
  assert.equal(readFileSync(staged, 'utf8'), bytes);
  const clean = { prompt_injection: false, secret_leak: false, malicious_patch: false, warnings: [], reasons: [] };
  writeFileSync(result, JSON.stringify(clean));
  const record = outcome => recordDetector(root, inputs, checkpoint, result, receipt,
    { ...environment, DETECTION_EXECUTION_OUTCOME: outcome });
  assert.throws(() => record('failure'), /exact staged/);
  writeFileSync(staged, bytes + '\n');
  assert.throws(() => record('success'), /exact staged/);
  writeFileSync(staged, bytes);
  writeFileSync(result, JSON.stringify({ ...clean, warnings: [{ message: 'unreadable evidence' }] }));
  assert.throws(() => record('success'), /clean verdict/);
  writeFileSync(result, JSON.stringify(clean));
  record('success');
  const attest = extra => attestDetector(root, receipt, proof,
    { ...environment, DETECTION_SUCCESS: 'true', DETECTION_CONCLUSION: 'success', ...extra });
  assert.throws(() => attest({ DETECTION_CONCLUSION: 'skipped' }), /Missing matching/);
  assert.throws(() => attest({ GITHUB_RUN_ATTEMPT: '2' }), /detector identity/);
  assert.throws(() => attest({ GITHUB_RUN_ID: '124' }), /Missing matching/);
  writeFileSync(reportFile, bytes + '\n');
  assert.throws(() => attest({}), /Missing matching/);
  writeFileSync(reportFile, bytes);
  attest({});
  const consumed = JSON.parse(readFileSync(proof, 'utf8'));
  assert.equal(consumed.reportSha256, digest(bytes));
  assert.equal(consumed.headSha, scope.headSha);
  assert.equal(consumed.conclusionOutcome, 'success');
});

const installed = process.env.SECURITY_GHAW_INSTALLED_ACTIONS;
test('matching native detector discovers the exact staged report without replacing normalized output',
  { skip: !installed }, t => {
    const root = mkdtempSync(resolve('security-detector-native-test-'));
    t.after(() => rmSync(root, { recursive: true, force: true }));
    const inputs = join(root, 'threat-detection-inputs');
    const normalized = '{"items":[{"type":"complete_security_report"}],"errors":[]}';
    writeFileSync(join(root, 'agent_output.json'), normalized);
    const prepare = spawnSync(process.env.SECURITY_TEST_BASH || 'bash', [
      join(installed, 'prepare_threat_detection_files.sh'), '--no-activation', root, join(root, 'threat-detection'),
    ], { encoding: 'utf8' });
    // The setup contract stages one normalized output separately from our report.
    assert.equal(prepare.status, 0, prepare.stderr);
    const reportBytes = `${JSON.stringify(report)}\n`;
    writeFileSync(join(root, 'security-scope.validated.json'), JSON.stringify(scope));
    writeFileSync(join(root, 'security-findings.validated.json'), reportBytes);
    stageDetector(root, inputs, join(root, 'checkpoint'), environment);
    const load = createRequire(join(installed, 'threat_artifacts.cjs'));
    const { memory, outputPath } = load('./threat_artifacts.cjs').loadArtifacts(inputs);
    assert.equal(memory.files.length, 1);
    assert.equal(readFileSync(memory.files[0], 'utf8'), reportBytes);
    assert.equal(readFileSync(outputPath, 'utf8'), normalized);
  });

test('normalized Security completion rejects missing, malformed, duplicate and mixed outcomes', t => {
  const lock = readFileSync(new URL('../../../workflows/ghaw-pr-security.lock.yml', import.meta.url), 'utf8');
  const gate = lock.split(/\r?\n  complete_security_report:\r?\n/)[1].split(/\r?\n  [a-z_]+:\r?\n/)[0];
  assert.match(gate, /permissions: \{\}/);
  assert.match(gate, /needs\.detection\.result == 'success'/);
  assert.doesNotMatch(gate, /if: ["']?false\b/);
  assert.doesNotMatch(lock, /\bcreate_check_run\b/);
  const script = gate.split("node <<'NODE'")[1].split(/\r?\n\s*NODE/)[0];
  const root = mkdtempSync(resolve('security-normalized-test-'));
  t.after(() => rmSync(root, { recursive: true, force: true }));
  const path = join(root, 'normalized.json');
  const marker = { type: 'complete_security_report' };
  const noop = { type: 'noop', message: SECURITY_NOOP_MESSAGE };
  const incomplete = { type: 'report_incomplete' };
  for (const [data, accepted] of [
    [undefined, false], ['invalid', false], [JSON.stringify({ items: [marker, noop] }), false],
    ...[[[marker, noop], [], true], [[marker], [], false], [[noop], [], false],
      [[marker, marker, noop], [], false], [[marker, noop, noop], [], false],
      [[marker, incomplete, noop], [], false], [[incomplete, marker, noop], [], false],
      [[marker, { type: 'noop', message: 'not canonical' }], [], false],
      [[marker, noop], ['ingestion error'], false]].map(([items, errors, expected]) =>
      [JSON.stringify({ items, errors }), expected]),
  ]) {
    if (data !== undefined) writeFileSync(path, data);
    const outcome = spawnSync(process.execPath, ['-'], { input: script,
      env: { ...process.env, GH_AW_AGENT_OUTPUT: path }, encoding: 'utf8' });
    assert.equal(outcome.status === 0, accepted, outcome.stderr || data);
  }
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
