import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import childProcess, { execFileSync, spawnSync } from 'node:child_process';
import { chmodSync, mkdirSync, mkdtempSync, readFileSync, rmSync, symlinkSync, unlinkSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { createRequire, syncBuiltinESMExports } from 'node:module';
import test from 'node:test';
import { fileURLToPath, pathToFileURL } from 'node:url';
import {
  SECURITY_NOOP_MESSAGE, buildScope, classifyPath, createReportTemplate, normalizePath, validatePatch, validateSummaryMarkdown,
  validateQueuedOutput, validateReport, validateProposal, validateCandidate, stageRepairFiles, validateRepairScope,
  submitSecurityReport, readSecurityDiff, readImmutableHunks, readSecuritySource, inspectSecurityRepair, writeSecurityRepair, replaceSecurityRepairText, verifyCredentialFree,
  publicationDecision, validatePublicationRun, preparePublication, validateRepairChanges, validateRepairTargetPath,
  createDetectorPublicationProof, validateDetectorPublicationProof, validateDetectorExecutionJobs,
  TRUSTED_GUIDANCE_ROOTS, isTrustedGuidancePath,
  CI_DEFINITION_PATHS, validateCiDefinition, validateCiRun, validateCiPull, validateCiArtifacts, verifyCiSecurity,
} from './security-review.mjs';
import { PREPARE_SHA256, INSTALL_SHA256, consumedBinding, stageDetectorInputs, verifyDetectorInputs,
  completeHostDetector, validateOriginalOutcomes, validateNativeConclusionOutput } from '../../../scripts/ghaw-pr-security/security-detector.mjs';

const BASE = '1'.repeat(40);
test('native trusted guidance exclusions are exactly the four setup roots', () => {
  assert.deepEqual(TRUSTED_GUIDANCE_ROOTS, ['.github', '.agents', 'AGENTS.md', '.mcp.json']);
  for (const path of ['.github', '.github/workflows/ci.yml', '.agents', '.agents/a.md', 'AGENTS.md', '.mcp.json']) {
    assert.equal(isTrustedGuidancePath(path), true);
  }
  for (const path of ['.github-other/a', '.agents-backup/a', 'AGENTS.md.bak', 'docs/AGENTS.md', '.mcp.json/a', 'tools/wta/src/main.rs']) {
    assert.equal(isTrustedGuidancePath(path), false);
  }
});
const tmpdir = () => {
  const directory = join(process.cwd(), 'Generated Files');
  mkdirSync(directory, { recursive: true });
  return directory;
};
const HEAD = '2'.repeat(40);
const PATCH_TEXT = 'diff --git a/tools/wta/src/master/mod.rs b/tools/wta/src/master/mod.rs\n--- a/tools/wta/src/master/mod.rs\n+++ b/tools/wta/src/master/mod.rs\n@@ -20 +20 @@\n-Changed source.\n+Bound owner.\n';
const PATCH_SHA256 = createHash('sha256').update(PATCH_TEXT).digest('hex');
const REGULAR_TREE_MODES = { baseMode: '100644', headMode: '100644', baseType: 'blob', headType: 'blob' };
const SUMMARY_MD = '## Security review\n\nNo introduced security regression found.\n\n| Severity | Status/Fix | Finding | Location | Evidence/Reason | Validation | Commit |\n| --- | --- | --- | --- | --- | --- | --- |\n| — | No findings | — | — | Immutable source reviewed | No build or test run | — |\n';
const PROPOSAL_MD = '## Security review\n\nOne HIGH source-approved proposal.\n\n| Severity | Status/Fix | Finding | Location | Evidence/Reason | Validation | Commit |\n| --- | --- | --- | --- | --- | --- | --- |\n| HIGH | Proposed fix | Owner binding | tools/wta/src/master/mod.rs | Source-reviewed owner lookup | Original PR reviewer owns validation | {{commit:1}} |\n\nProposed fixes are not built or tested by this workflow. The original PR reviewer (human or agent) owns build/test validation and may revert the dedicated fix commit.\n';

function publicationJobs(sameRepo) {
  return ['agent', 'detection', 'safe_outputs', 'publication_gate', ...(sameRepo ? ['finalize'] : [])]
    .map(name => ({
      name, run_id: 123, run_attempt: 1, status: 'completed', conclusion: 'success',
      ...(name === 'publication_gate' ? { steps: [
        'Attest successful generated detector outcome', 'Upload trusted detector publication proof',
      ].map(name => ({ name, status: 'completed', conclusion: 'success' })) } : {}),
      ...(name === 'detection' ? { steps: [
        'Conclude detector for publication', 'Attest original detector outcomes on host', 'Upload trusted host detector completion',
      ].map(name => ({ name, status: 'completed', conclusion: 'success' })) } : {}),
    }));
}

function detectorProof(current, candidate, patch = '', workflowSha = current.observedBaseSha) {
  const environment = {
    DETECTION_SUCCESS: 'true', DETECTION_CONCLUSION: 'success', GITHUB_REPOSITORY: 'owner/repo',
    GITHUB_RUN_ID: '123', GITHUB_RUN_ATTEMPT: '1', TRUSTED_SHA: workflowSha,
    EXPECTED_WORKFLOW_SHA: workflowSha,
    EXPECTED_BASE_SHA: current.observedBaseSha, EXPECTED_HEAD_SHA: current.headSha,
    COMPARISON_BASE_SHA: current.baseSha, PR_NUMBER: String(current.prNumber),
  };
  return createDetectorPublicationProof(environment, current, JSON.stringify(candidate), patch,
    detectorEvidence(environment, current, JSON.stringify(candidate), patch));
}

function detectorEvidence(environment, scope, bytes, patch = '') {
  return {
    executionOutcome: 'success', conclusionOutcome: 'success', consumed: consumedBinding(environment, scope, bytes, patch),
    result: { prompt_injection: false, secret_leak: false, malicious_patch: false, reasons: [], warnings: [] },
  };
}
function detectorArtifact(base = BASE) {
  return { name: 'ghaw-pr-security-detector-proof-123-1-17', expired: false, workflow_run: { id: 123, head_sha: base } };
}

test('queued noop rejects model content, missing message, unknown and prototype fields', () => {
  const fixed = { type: 'noop', message: SECURITY_NOOP_MESSAGE };
  for (const mode of ['guide', 'repair']) {
    validateQueuedOutput({ mode }, { items: [fixed], errors: [] });
    for (const item of [
      { type: 'noop' }, { ...fixed, message: 'DUMMY_DIFF_CODE_SENTINEL' },
      { ...fixed, message: 'github_pat_DUMMY_CREDENTIAL_SENTINEL_12345678901234567890' },
      { ...fixed, reason: 'DUMMY_REASON_SENTINEL' },
      { ...fixed, id: 'DUMMY_MODEL_ID_SENTINEL' },
      JSON.parse(`{"type":"noop","message":${JSON.stringify(SECURITY_NOOP_MESSAGE)},"__proto__":{"secret":"DUMMY"}}`),
      Object.assign(Object.create({ secret: 'DUMMY' }), fixed),
      Object.assign(Object.create(null), fixed),
      { ...fixed, [Symbol('secret')]: 'DUMMY' },
    ]) assert.throws(() => validateQueuedOutput({ mode }, { items: [item], errors: [] }), /fixed payload/);
  }
});

test('controller concurrency isolates rejected CI completions and stale attempts', () => {
  const controller = readFileSync(new URL('../../../workflows/ghaw-pr-security-controller.yml', import.meta.url), 'utf8');
  const template = controller.match(/^  group: (.+)$/m)?.[1];
  assert(template);
  const groupFor = source => {
    const group = template.replace(/\$\{\{\s*github\.event\.workflow_run\.(\w+)\s*\}\}/g,
      (_, field) => {
        assert(Object.hasOwn(source, field));
        return String(source[field]);
      });
    assert(!group.includes('${{'));
    return group;
  };
  const valid = { id: 99, run_attempt: 2, head_branch: 'topic', event: 'pull_request',
    conclusion: 'success', head_repository: { id: 42 }, head_sha: HEAD };
  for (const rejected of [
    { ...valid, id: 100, event: 'workflow_dispatch' },
    { ...valid, id: 101, conclusion: 'failure' },
    { ...valid, id: 102, head_repository: { id: 84 } },
    { ...valid, id: 98, head_sha: BASE },
    { ...valid, run_attempt: 1 },
  ]) assert.notEqual(groupFor(valid), groupFor(rejected));
  assert.equal(groupFor(valid), groupFor(structuredClone(valid)));
});

test('controller reports execution status on the admitted PR commit, not the workflow_run default branch', async () => {
  const controller = readFileSync(new URL('../../../workflows/ghaw-pr-security-controller.yml', import.meta.url), 'utf8');
  const pending = controller.split('      - name: Mark admitted PR review pending')[1]
    ?.split('          script: |')[1]?.split('\n      - name:')[0];
  const final = controller.split('      - name: Publish admitted PR review outcome')[1]
    ?.split('          script: |')[1];
  assert(pending && final, 'Both pending and final PR statuses are required.');
  const execute = script => new (Object.getPrototypeOf(async function () {}).constructor)(
    'github', 'context', 'process', 'core', script);
  const context = { repo: { owner: 'owner', repo: 'repo' }, runId: 456,
    sha: BASE, serverUrl: 'https://github.com' };
  for (const [analysis, applicable, repair, report, blocking, expected] of [
    ['success', 'true', 'skipped', 'success', 'false', 'success'],
    ['success', 'true', 'success', 'success', 'false', 'success'],
    ['success', 'false', 'skipped', 'skipped', '', 'success'],
    ['failure', 'true', 'skipped', 'success', 'true', 'failure'],
    ['failure', 'true', 'skipped', 'failure', 'true', 'failure'],
    ['failure', 'true', 'skipped', 'skipped', 'true', 'failure'],
    ['failure', 'true', 'skipped', 'skipped', '', 'neutral'],
    ['cancelled', 'true', 'skipped', 'skipped', '', 'neutral'],
    ['success', 'true', 'skipped', 'skipped', '', 'neutral'],
    ['success', 'true', 'failure', 'skipped', 'false', 'failure'],
    ['success', 'true', 'success', 'failure', 'false', 'neutral'],
  ]) {
    const calls = [], outputs = {};
    const github = { rest: { checks: {
      create: async value => { calls.push(value); return { data: { id: 1234 } }; },
      update: async value => calls.push(value),
    } } };
    const core = { setOutput: (key, value) => { outputs[key] = value; } };
    const process = { env: { REVIEWED_HEAD_SHA: HEAD, PR_NUMBER: '17', ANALYSIS_RESULT: analysis,
      SCOPE_APPLICABLE: applicable, REPAIR_RESULT: repair, REPORT_RESULT: report,
      REVIEW_BLOCKING: blocking, CANONICAL_RESULT: blocking ? 'success' : 'failure',
      PUBLICATION: repair === 'skipped' ? 'none' : 'push',
      DIAGNOSTIC_RUN_URL: analysis !== 'success' ? 'https://github.com/owner/repo/actions/runs/789' : '',
      GITHUB_RUN_ATTEMPT: '1' } };
    await execute(pending)(github, context, process, core);
    process.env.REVIEW_CHECK_ID = outputs.review_check_id;
    await execute(final)(github, context, process, core);
    assert.deepEqual(calls.map(value => value.status), ['in_progress', 'completed']);
    assert.equal(calls[0].head_sha, HEAD);
    assert.equal(calls[1].check_run_id, 1234);
    assert.equal(calls[1].conclusion, expected);
    assert.ok(calls[1].output.summary.startsWith('## Security · Review\n\n'));
    if (expected === 'failure' && report !== 'success')
      assert.match(calls[1].output.summary, /Publication incomplete/);
    assert(calls[0].details_url.endsWith('/actions/runs/456'));
    const diagnosticRun = process.env.DIAGNOSTIC_RUN_URL ? '789' : '456';
    assert(calls[1].details_url.endsWith(`/actions/runs/${expected === 'neutral' ? diagnosticRun : '456'}`));
    if (expected === 'failure') assert.equal(calls[1].output.title, 'Changes required');
    else if (expected === 'neutral') {
      assert.equal(calls[1].output.title, 'Security review unavailable');
      assert.match(calls[1].output.summary, /No security conclusion/);
      assert(calls[1].output.summary.includes(`/actions/runs/${diagnosticRun}`));
    }
  }
  const github = { rest: { checks: {
    create: async () => assert.fail('No admitted head; no check write.'),
    update: async () => assert.fail('No admitted head; no check write.'),
  } } };
  for (const script of [pending, final]) {
    await assert.rejects(execute(script)(github, context, { env: { REVIEWED_HEAD_SHA: '', PR_NUMBER: '17' } }),
      /Invalid admitted review identity/);
  }
});

test('a late older review outcome cannot replace a newer completed check on the same head', async () => {
  const controller = readFileSync(new URL('../../../workflows/ghaw-pr-security-controller.yml', import.meta.url), 'utf8');
  const pending = controller.split('      - name: Mark admitted PR review pending')[1]
    .split('          script: |')[1].split('\n      - name:')[0];
  const final = controller.split('      - name: Publish admitted PR review outcome')[1]
    .split('          script: |')[1];
  const execute = script => new (Object.getPrototypeOf(async function () {}).constructor)(
    'github', 'context', 'process', 'core', script);
  let sharedStatus;
  const checks = new Map();
  const github = { rest: {
    repos: { createCommitStatus: async value => { sharedStatus = value.state; } },
    checks: {
      create: async value => {
        const id = checks.size + 1;
        checks.set(id, value);
        return { data: { id } };
      },
      update: async value => checks.set(value.check_run_id, { ...checks.get(value.check_run_id), ...value }),
    },
  } };
  const make = runId => {
    const outputs = {};
    return { outputs, context: { repo: { owner: 'owner', repo: 'repo' }, runId },
      process: { env: { REVIEWED_HEAD_SHA: HEAD, PR_NUMBER: '17', GITHUB_RUN_ATTEMPT: '1' } },
      core: { setOutput: (key, value) => { outputs[key] = value; } } };
  };
  const older = make(456), newer = make(457);
  for (const run of [older, newer]) {
    await execute(pending)(github, run.context, run.process, run.core);
    run.process.env.REVIEW_CHECK_ID = String(run.outputs.review_check_id ?? '');
  }
  Object.assign(newer.process.env, { ANALYSIS_RESULT: 'success', SCOPE_APPLICABLE: 'true',
    CANONICAL_RESULT: 'success', REVIEW_BLOCKING: 'false', REPAIR_RESULT: 'skipped', REPORT_RESULT: 'success' });
  Object.assign(older.process.env, { ANALYSIS_RESULT: 'failure', SCOPE_APPLICABLE: 'true',
    CANONICAL_RESULT: 'failure', REPAIR_RESULT: 'skipped', REPORT_RESULT: 'skipped' });
  await execute(final)(github, newer.context, newer.process, newer.core);
  await execute(final)(github, older.context, older.process, older.core);
  const newerResult = checks.get(Number(newer.outputs.review_check_id))?.conclusion ?? sharedStatus;
  assert.equal(newerResult, 'success');
  assert.equal(checks.size, 2);
});

test('controller separates repair writes from PR reporting after canonical validation', () => {
  const controller = readFileSync(new URL('../../../workflows/ghaw-pr-security-controller.yml', import.meta.url), 'utf8');
  assert(controller.includes('permissions: {}'));
  const analysis = controller.split('  security-review:')[1].split('  publish-repair:')[0];
  assert(analysis.includes('contents: read'));
  assert(analysis.includes('actions: write'));
  assert(!analysis.includes('contents: write'));
  assert(!analysis.includes('issues: write'));
  assert(!analysis.includes('git push'));
  assert(analysis.includes('prepare-publication'));
  assert(analysis.indexOf('Canonicalize worker') < analysis.indexOf('Upload canonical publication handoff'));
  const repair = controller.split('  publish-repair:')[1].split('  publish-report:')[0];
  assert(repair.includes("outputs.publication == 'push'"));
  assert(repair.includes('contents: write'));
  assert(!repair.includes('issues: write'));
  assert(!repair.includes('actions: write'));
  assert(repair.includes('ref: ${{ github.workflow_sha }}'));
  assert(repair.includes('commit-repairs'));
  assert(repair.includes('--scope "$canonical/security-scope.json"'));
  assert(repair.includes('--report "$canonical/security-findings.json"'));
  assert(repair.includes('Upload published per-finding commit receipt'));
  assert(!repair.includes('git commit-tree'));
  assert(repair.includes('--force-with-lease="refs/heads/$HEAD_REF:$EXPECTED_HEAD_SHA"'));
  assert(repair.includes('git merge-base --is-ancestor'));
  assert(repair.includes('EXPECTED_BASE_SHA: ${{ needs.security-review.outputs.base_sha }}'));
  assert(repair.includes('jq -r .base.sha'));
  const identityChecks = [...repair.matchAll(/^          verify_live_pr_identity\r?$/gm)];
  assert.equal(identityChecks.length, 2);
  assert(repair.indexOf('fetch --no-tags') < identityChecks[0].index);
  assert(identityChecks[0].index < repair.indexOf('commit-repairs'));
  assert(identityChecks[1].index < repair.indexOf('push --force-with-lease'));
  const guidance = controller.split('  publish-report:')[1];
  assert(guidance.includes('needs: [security-review, publish-repair]'));
  assert(guidance.includes("needs.publish-repair.result == 'success'"));
  assert(guidance.includes('pull-requests: write'));
  assert(!guidance.includes('issues: write'));
  assert(guidance.includes('contents: read'));
  assert(!guidance.includes('contents: write'));
  assert(!guidance.includes('actions: write'));
  assert(guidance.includes('reviewed-head: ${head}'));
  assert(guidance.includes('existing.body !== body'));
  assert(!guidance.includes('render-published-report'));
  assert(guidance.includes('report.summaryMarkdown'));
  assert(guidance.includes('{{commit:'));
  assert(guidance.includes('receipt.commits'));
  for (const publisher of [repair, guidance]) assert(publisher.includes("outputs.detector_attested == 'true'"));
  assert(analysis.includes('--detector-proof'));
  assert(!controller.includes('--proof '));
  assert(!controller.includes('windows-proof'));
  assert(!/\$\{\{\s*github\.event\.pull_request\.(?:title|body|head\.ref)/.test(
    [...controller.matchAll(/        run: \|\r?\n([\s\S]*?)(?=\r?\n      -|\r?\n  [a-z-]+:|$)/g)].map(m => m[1]).join('\n')));
});

test('all controller stages load workflow code when the PR base predates the reviewer', t => {
  const controller = readFileSync(new URL('../../../workflows/ghaw-pr-security-controller.yml', import.meta.url), 'utf8');
  const root = mkdtempSync(join(tmpdir(), 'security-controller-checkout-'));
  t.after(() => rmSync(root, { recursive: true, force: true }));
  const git = args => execFileSync('git', args, { cwd: root, encoding: 'utf8', timeout: 15000 }).trim();
  const commit = subject => {
    git(['add', '--all']);
    git(['-c', 'user.name=Fixture', '-c', 'user.email=fixture@example.invalid', 'commit', '--quiet', '-m', subject]);
    return git(['rev-parse', 'HEAD']);
  };
  git(['init', '--quiet', '--initial-branch=main']);
  const source = join(root, 'tools', 'wta', 'src', 'main.rs');
  mkdirSync(join(root, 'tools', 'wta', 'src'), { recursive: true });
  writeFileSync(source, 'fn value() -> usize { 1 }\n');
  const base = commit('PR base before the reviewer existed');
  git(['checkout', '--quiet', '-b', 'topic']);
  writeFileSync(source, 'fn value() -> usize { 2 }\n');
  const head = commit('Reviewed source change');
  git(['checkout', '--quiet', 'main']);
  const scripts = join(root, '.github', 'skills', 'pr-security', 'scripts');
  mkdirSync(scripts, { recursive: true });
  const helper = join(scripts, 'security-review.mjs');
  writeFileSync(helper, readFileSync(new URL('./security-review.mjs', import.meta.url)));
  mkdirSync(join(root, '.github', 'workflows'));
  writeFileSync(join(root, '.github', 'workflows', 'ghaw-pr-security-controller.yml'), controller);
  commit('Install trusted controller and helper');
  git(['-c', 'user.name=Fixture', '-c', 'user.email=fixture@example.invalid',
    'merge', '--quiet', '--no-ff', '-m', 'Workflow merge revision', 'topic']);
  const trusted = git(['rev-parse', 'HEAD']);
  assert.equal(git(['merge-base', trusted, head]), head);
  const context = { 'github.workflow_sha': trusted, 'github.event.pull_request.base.sha': base };
  const refs = [...controller.matchAll(/^\s+ref: \$\{\{\s*([^}]+?)\s*\}\}/gm)];
  assert.equal(refs.length, 3, 'exercise scope resolution, repair publication and report publication');
  for (const [index, match] of refs.entries()) {
    assert(Object.hasOwn(context, match[1]));
    git(['checkout', '--quiet', '--detach', context[match[1]]]);
    const output = join(root, '.git', `scope-${index}.json`);
    execFileSync(process.execPath, [helper, 'scope', '--base', base, '--head', head,
      '--pr', '42', '--relation', 'same-repo', '--mode', 'repair', '--output', output],
    { cwd: root, timeout: 15000, stdio: 'pipe' });
    const scope = JSON.parse(readFileSync(output, 'utf8'));
    assert.equal(scope.baseSha, base);
    assert.equal(scope.observedBaseSha, base);
    assert.equal(scope.headSha, head);
    assert.equal(git(['rev-parse', 'HEAD']), trusted);
  }
  assert(controller.includes('BASE_SHA: ${{ steps.admission.outputs.base_sha }}'));
  assert(controller.includes('EXPECTED_HEAD_SHA: ${{ steps.admission.outputs.head_sha }}'));
});

test('compiled repair worker attests generated detector outputs only after detection in a native job', () => {
  for (const name of ['ghaw-pr-security']) {
    const markdown = readFileSync(new URL(`../../../workflows/${name}.md`, import.meta.url), 'utf8');
    const lock = readFileSync(new URL(`../../../workflows/${name}.lock.yml`, import.meta.url), 'utf8');
    for (const source of [markdown, lock]) {
      const gate = source.split('  publication_gate:')[1].split(/\r?\n(?:safe-outputs:|  [a-z_]+:)/)[0];
      assert(gate, 'native publication gate exists');
      assert.match(gate, /needs:[^\n]*(?:agent|\r?\n)/);
      assert(gate.includes('detection'));
      assert(source.includes('Install trusted exact-input detector binding'));
      assert(source.includes('security-detector.mjs prepare'));
      assert(gate.includes('DETECTION_SUCCESS: ${{ needs.detection.outputs.detection_success }}'));
      assert(gate.includes('DETECTION_CONCLUSION: ${{ needs.detection.outputs.detection_conclusion }}'));
      assert(gate.includes('ref: ${{ github.workflow_sha }}'));
      assert(gate.includes('attest-detector'));
      assert(gate.includes('ghaw-pr-security-detector-proof-${{ github.run_id }}-${{ github.run_attempt }}'));
      assert(!gate.includes('continue-on-error'));
      assert(!gate.includes('always()'));
      assert(!gate.includes('contents: write'));
      assert(!source.includes('validate_windows:'));
      assert(!source.includes('ghaw-pr-security-validate-windows'));
      assert(!source.includes('security-repair.result.json'));
      assert(!/security-review\.mjs["']?\s+attest(?:\s|\\n)/.test(source));
    }
  }
});

test('worker trusted revision metadata identifies workflow source, not candidate head', () => {
  for (const name of ['ghaw-pr-security']) {
    for (const suffix of ['md', 'lock.yml']) {
      const worker = readFileSync(new URL(`../../../workflows/${name}.${suffix}`, import.meta.url), 'utf8');
      assert(worker.includes('trusted_code_revision=$TRUSTED_WORKFLOW_SHA'));
      assert(!worker.includes('trusted_code_revision=$EXPECTED_HEAD_SHA'));
    }
  }
});

test('controller separates cached PR base from new worker SHA and rejects dispatch races', async () => {
  const controller = readFileSync(new URL('../../../workflows/ghaw-pr-security-controller.yml', import.meta.url), 'utf8');
  const script = controller.split('      - name: Dispatch and wait for security worker')[1]
    .split('          script: |')[1].split('\n      - name: Canonicalize worker')[0];
  const execute = new (Object.getPrototypeOf(async function () {}).constructor)(
    'github', 'context', 'core', 'process', script);
  for (const variant of ['current', 'new-worker', 'stale-pr', 'dispatch-race', 'wrong-ref', 'wrong-type',
    'missing-worker-ref', 'api-failure', 'post-read-race']) {
    let dispatched = false;
    const outputs = {};
    const context = { repo: { owner: 'owner', repo: 'repo' }, runId: 123, runAttempt: 1,
      payload: { repository: { id: 42, default_branch: variant === 'missing-worker-ref' ? undefined : 'main' } } };
    const env = { EXPECTED_BASE_SHA: BASE, EXPECTED_HEAD_SHA: HEAD, COMPARISON_BASE_SHA: BASE,
      WORKER: 'ghaw-pr-security.lock.yml', PR_NUMBER: '17', BASE_REF: 'release/nested',
      HEAD_REF: 'topic', HEAD_REPO: 'owner/repo', CI_RUN_ID: '99', CI_RUN_ATTEMPT: '2', GITHUB_RUN_ATTEMPT: '1' };
    let refReads = 0;
    const workerSha = variant === 'new-worker' ? '3'.repeat(40) : BASE;
    const github = {
      rest: {
        pulls: { get: async () => ({ data: { number: 17, state: 'open',
          head: { sha: variant === 'stale-pr' ? BASE : HEAD, ref: 'topic', repo: { id: 42, full_name: 'owner/repo' } },
          base: { sha: BASE, ref: 'release/nested' } } }) },
        git: { getRef: async args => {
          refReads++;
          assert.equal(args.ref, 'heads/main');
          if (variant === 'api-failure') throw new Error('API unavailable');
          return { data: { ref: variant === 'wrong-ref' ? 'refs/heads/other' : 'refs/heads/main',
            object: { type: variant === 'wrong-type' ? 'tag' : 'commit',
              sha: variant === 'dispatch-race' && refReads === 2 ? HEAD : workerSha } } };
        } },
        actions: { getWorkflowRun: async () => ({ data: { status: 'completed',
          conclusion: variant === 'post-read-race' ? 'failure' : 'success', html_url: 'https://example.invalid/run' } }) },
      },
      request: async (route, args) => {
        dispatched = true;
        assert.equal(args.ref, 'main');
        assert.equal(args.inputs.expected_base_sha, BASE);
        assert.equal(args.inputs.expected_workflow_sha, workerSha);
        assert.equal(args.inputs.ci_run_id, '99');
        assert.equal(args.inputs.ci_run_attempt, '2');
        return { data: { workflow_run_id: 321 } };
      },
    };
    const run = () => execute(github, context, { setOutput: (key, value) => { outputs[key] = value; } }, { env });
    if (['current', 'new-worker', 'post-read-race'].includes(variant)) {
      await run();
      assert.equal(dispatched, true);
      assert.equal(outputs.conclusion, variant === 'post-read-race' ? 'failure' : 'success');
    } else {
      await assert.rejects(run, /API unavailable|Stale PR|Invalid trusted worker|changed before dispatch/);
      assert.equal(dispatched, false);
    }
    assert.equal(env.EXPECTED_BASE_SHA, BASE);
  }
  assert(controller.includes('[ "$WORKER_CONCLUSION" = success ]'));
});

test('controller correlates dispatched runs beyond the first page with the same immutable identity', async () => {
  const controller = readFileSync(new URL('../../../workflows/ghaw-pr-security-controller.yml', import.meta.url), 'utf8');
  const script = controller.split('      - name: Dispatch and wait for security worker')[1]
    .split('          script: |')[1].split('\n      - name: Canonicalize worker')[0];
  const execute = new (Object.getPrototypeOf(async function () {}).constructor)(
    'github', 'context', 'core', 'process', 'setTimeout', script);
  const context = { repo: { owner: 'owner', repo: 'repo' }, runId: 123, runAttempt: 1,
    payload: { repository: { id: 42, default_branch: 'main' } } };
  const outputs = {};
  let listed = false;
  const github = {
    rest: {
      pulls: { get: async () => ({ data: { number: 17, state: 'open',
        head: { sha: HEAD, ref: 'topic', repo: { id: 42, full_name: 'owner/repo' } },
        base: { sha: BASE, ref: 'release/nested' } } }) },
      git: { getRef: async () => ({ data: { ref: 'refs/heads/main', object: { type: 'commit', sha: BASE } } }) },
      actions: {
        listWorkflowRuns: () => { throw new Error('Unpaginated listing must not be used'); },
        getWorkflowRun: async args => {
          assert.equal(args.run_id, 321);
          return { data: { status: 'completed', conclusion: 'success', html_url: 'https://example.invalid/run' } };
        },
      },
    },
    request: async () => ({ data: {} }),
    paginate: async (endpoint, args) => {
      assert.equal(endpoint, github.rest.actions.listWorkflowRuns);
      assert.equal(args.workflow_id, 'ghaw-pr-security.lock.yml');
      assert.equal(args.branch, 'main');
      assert.equal(args.event, 'workflow_dispatch');
      assert.equal(args.per_page, 100);
      assert.match(args.created, /^>=\d{4}-\d{2}-\d{2}T/);
      listed = true;
      return [
        ...Array.from({ length: 100 }, () => ({ id: 999, created_at: new Date().toISOString(), display_title: 'unrelated' })),
        { id: 321, created_at: new Date().toISOString(), display_title: `ghaw-pr-security-17-${HEAD}-123-1` },
      ];
    },
  };
  await execute(github, context, { setOutput: (key, value) => { outputs[key] = value; } },
    { env: { EXPECTED_BASE_SHA: BASE, EXPECTED_HEAD_SHA: HEAD, COMPARISON_BASE_SHA: BASE,
      WORKER: 'ghaw-pr-security.lock.yml', PR_NUMBER: '17', BASE_REF: 'release/nested',
      HEAD_REF: 'topic', HEAD_REPO: 'owner/repo', GITHUB_RUN_ATTEMPT: '1' } }, resolve => resolve());
  assert.equal(listed, true);
  assert.equal(outputs.run_id, '321');
  assert.equal(outputs.conclusion, 'success');
});

test('typed detector proof rejects warning, cancelled, missing and self-reported success', () => {
  for (const relation of ['same-repo', 'fork']) {
    const current = buildScope(BASE, HEAD, 17, relation, 'M\0tools/wta/src/master/mod.rs\0', BASE,
      relation === 'same-repo' ? 'repair' : 'guide');
    const candidate = { ...createReportTemplate(current), summary: 'Detector binding fixture.' };
    const environment = {
      DETECTION_SUCCESS: 'true', DETECTION_CONCLUSION: 'success', GITHUB_REPOSITORY: 'owner/repo',
      GITHUB_RUN_ID: '123', GITHUB_RUN_ATTEMPT: '1', TRUSTED_SHA: BASE, EXPECTED_BASE_SHA: BASE,
      EXPECTED_WORKFLOW_SHA: BASE,
      EXPECTED_HEAD_SHA: HEAD, COMPARISON_BASE_SHA: BASE, PR_NUMBER: '17',
    };
    const bytes = JSON.stringify(candidate);
    const evidence = detectorEvidence(environment, current, bytes);
    for (const extra of [
      { DETECTION_SUCCESS: undefined }, { DETECTION_SUCCESS: '' }, { DETECTION_SUCCESS: 'false' },
      { DETECTION_SUCCESS: true }, { DETECTION_SUCCESS: 'TRUE' },
      ...['warning', 'failure', 'cancelled', 'skipped', '', undefined].map(DETECTION_CONCLUSION => ({ DETECTION_CONCLUSION })),
    ]) assert.throws(() => createDetectorPublicationProof({ ...environment, ...extra }, current, bytes), /explicit successful/);
    const proof = createDetectorPublicationProof(environment, current, bytes, '', evidence);
    for (const executionOutcome of ['failure', 'cancelled', 'skipped', undefined]) {
      assert.throws(() => createDetectorPublicationProof(environment, current, bytes, '',
        { ...evidence, executionOutcome }), /explicit successful/);
    }
    for (const conclusionOutcome of ['failure', 'cancelled', 'skipped', undefined]) {
      assert.throws(() => createDetectorPublicationProof(environment, current, bytes, '',
        { ...evidence, conclusionOutcome }), /explicit successful/);
    }
    for (const warnings of [
      [{ field: 'agent_output', code: 'ERR_VALIDATION', message: 'Missing structured output.' }],
      [{ field: 'patch', code: 'ERR_VALIDATION', message: 'No readable patch.' }],
      [{ field: 'prompt', code: 'ERR_VALIDATION', message: 'Missing prompt context.' }],
      [{ field: 'comment_memory', code: 'ERR_SYSTEM', message: 'Unreadable context.' }],
      null, 'warning', [{}],
    ]) assert.throws(() => createDetectorPublicationProof(environment, current, bytes, '',
      { ...evidence, result: { ...evidence.result, warnings } }), /no inspection warnings/);
    for (const consumed of [undefined, { ...evidence.consumed, executionExitCode: 1 },
      { ...evidence.consumed, runId: '124' }, { ...evidence.consumed, runAttempt: 2 },
      { ...evidence.consumed, sourceJob: 'agent' },
      { ...evidence.consumed, reportSha256: '0'.repeat(64) },
      { ...evidence.consumed, patchSha256: '0'.repeat(64) }]) {
      assert.throws(() => createDetectorPublicationProof(environment, current, bytes, '',
        { ...evidence, consumed }), /exact final publication inputs/);
    }
    const run = { id: 123, run_attempt: 1, head_sha: BASE };
    assert.doesNotThrow(() => validateDetectorPublicationProof(proof, run, current, bytes, '', 'owner/repo'));
    for (const [key, value] of Object.entries({
      version: 1, repository: 'wrong/repo', runId: '124', runAttempt: 2, sourceJob: 'agent',
      trustedWorkflowSha: HEAD, prNumber: 18, headSha: BASE, baseSha: HEAD, comparisonBaseSha: HEAD,
      scopeSha256: '0'.repeat(64), mode: 'other', repositoryRelation: 'other',
      detectionSuccess: 'true', detectionConclusion: 'warning', reportSha256: '0'.repeat(64),
      patchSha256: '0'.repeat(64), extraClaim: true,
    })) assert.throws(() => validateDetectorPublicationProof({ ...proof, [key]: value }, run, current, bytes, '', 'owner/repo'), /attestation/);
    assert.throws(() => validateDetectorPublicationProof(proof, run, current, `${bytes}\n`, '', 'owner/repo'), /attestation/);
    assert.throws(() => validateDetectorPublicationProof(proof, run, current, bytes, PATCH_TEXT, 'owner/repo'), /attestation/);
  }
});

test('actual PR report publisher verifies per-finding parent chains, idempotence and immutable identities', async () => {
  const controller = readFileSync(new URL('../../../workflows/ghaw-pr-security-controller.yml', import.meta.url), 'utf8');
  const script = "const fs = require('node:fs');" + controller.split("            const fs = require('node:fs');")[1]
    .split('\n  review-status:')[0];
  const execute = new (Object.getPrototypeOf(async function () {}).constructor)('require', 'github', 'context', 'process', 'core', script);
  const comparisonBase = '5'.repeat(40);
  const header = ['<!-- ghaw-pr-security -->', `<!-- reviewed-head: ${HEAD} -->`,
    `<!-- comparison-base: ${comparisonBase} -->`, '<!-- review-state: complete -->'];
  for (const mode of ['fork', 'same-no-patch', 'same-unpublished', 'same-repair']) {
  for (const existing of [false, true]) {
    for (const variant of ['current', 'same-body', 'initial-stale', 'closing-stale',
      'wrong-comparison', 'wrong-report-base', 'wrong-scope', ...(mode === 'same-repair'
      ? ['wrong-parent', 'missing-finding', 'duplicate-finding', 'wrong-final-head', 'extra-parent',
        'wrong-order', 'wrong-digest', 'changed-markdown', 'missing-token', 'duplicate-token', 'unknown-token'] : [])]) {
      let reads = 0;
      let writes = 0;
      let authored = ['same-repair', 'same-unpublished'].includes(mode)
        ? 'Agent-authored findings table.\n| HIGH | Proposed fix | First binding | owner.rs | Source trace | Reviewer validation | {{commit:1}} |\n| HIGH | Proposed fix | Second binding | route.rs | Source trace | Reviewer validation | {{commit:2}} |\n\nProposed fixes are not built or tested by this workflow. The original PR reviewer (human or agent) owns build/test validation and may revert the dedicated fix commit.\n'
        : SUMMARY_MD;
      if (variant === 'missing-token') authored = authored.replace('{{commit:2}}', '—');
      if (variant === 'duplicate-token') authored = authored.replace('{{commit:2}}', '{{commit:1}}');
      if (variant === 'unknown-token') authored = authored.replace('{{commit:2}}', '{{commit:9}}');
      const outcome = mode === 'same-repair'
        ? '**Proposed fixes committed — validate the changes and review remaining advice.**'
        : mode === 'same-unpublished' ? '**⚠️ Action needed: review the findings below. No fixes committed.**'
          : '**No source findings. Check coverage below.**';
      const prefix = `${header.join('\n')}\n\n## Security · Review\n\n${outcome}\n\nFull source review · [Workflow run](https://github.com/owner/repo/actions/runs/123)`;
      const bound = mode === 'same-repair'
        ? authored.replace('{{commit:1}}', `[${'4'.repeat(12)}](https://github.com/owner/repo/commit/${'4'.repeat(40)})`)
          .replace('{{commit:2}}', `[${'3'.repeat(12)}](https://github.com/owner/repo/commit/${'3'.repeat(40)})`)
        : mode === 'same-unpublished' ? authored.replace('{{commit:1}}', 'Not committed').replace('{{commit:2}}', 'Not committed') : authored;
      const publish = async args => {
        writes++;
        assert.deepEqual(args.body.split('\n', 4), header);
        assert.ok(args.body.startsWith(prefix));
        assert(args.body.includes(bound), 'agent Markdown survives publication except for literal commit-token binding');
        assert(!args.body.includes('{{commit:'));
        assert(!args.body.includes('Fixed and validated'));
      };
      const github = {
        rest: {
          pulls: { get: async () => {
            reads++;
            return { data: { head: { sha: mode === 'same-repair' ? '3'.repeat(40) : HEAD,
              repo: { id: mode === 'fork' ? 2 : 1 } },
              base: { sha: variant === 'initial-stale' || (variant === 'closing-stale' && reads === 2) ? HEAD : BASE } } };
          } },
          issues: { listComments: {}, createComment: publish, updateComment: publish },
          git: { getCommit: async ({ commit_sha }) => ({ data: { parents: [
            { sha: variant === 'wrong-parent' ? BASE : commit_sha === '3'.repeat(40) ? '4'.repeat(40) : HEAD },
            ...(variant === 'extra-parent' ? [{ sha: BASE }] : []),
          ] } }) },
        },
        paginate: async () => existing ? [{ id: 7, user: { login: 'github-actions[bot]' },
          body: variant === 'same-body'
            ? `${prefix}\n\n${bound}\n\nReviewed commit: \`${HEAD}\``
            : '<!-- ghaw-pr-security --> old report' }] : [],
      };
      const run = () => execute(name => {
        if (name === 'node:url') return { pathToFileURL };
        assert.equal(name, 'node:fs');
        return { readFileSync: path => {
          if (path.endsWith('security-repair-commits.json')) return JSON.stringify({
            headSha: HEAD, publishedHeadSha: variant === 'wrong-final-head' ? BASE : '3'.repeat(40),
            patchSha256: variant === 'wrong-digest' ? '0'.repeat(64) : PATCH_SHA256,
            commits: [
              { findingId: variant === 'wrong-order' ? 'ITSEC-SECOND' : 'ITSEC-FIRST', commitSha: '4'.repeat(40) },
              { findingId: variant === 'duplicate-finding' ? 'ITSEC-FIRST' : 'ITSEC-SECOND', commitSha: '3'.repeat(40) },
            ].slice(0, variant === 'missing-finding' ? 1 : 2),
          });
          if (path.endsWith('security-findings.json')) return JSON.stringify({
            headSha: HEAD, baseSha: variant === 'wrong-report-base' ? BASE : comparisonBase,
            scopeSha256: 'a'.repeat(64), summaryMarkdown: variant === 'changed-markdown' ? SUMMARY_MD : authored,
            findings: ['same-repair', 'same-unpublished'].includes(mode)
              ? ['ITSEC-FIRST', 'ITSEC-SECOND'].map(id => ({ id, fixDisposition: { state: 'proposed' } }))
                .concat(mode === 'same-unpublished' ? [{ id: 'ITSEC-BLOCKED', fixDisposition: { state: 'blocked' } }] : [])
              : [],
          });
          if (path.endsWith('security-scope.json')) return JSON.stringify({
            headSha: variant === 'wrong-scope' ? BASE : HEAD,
            baseSha: variant === 'wrong-comparison' ? BASE : comparisonBase, observedBaseSha: BASE,
            scopeSha256: 'a'.repeat(64), prNumber: 17, mode: mode === 'fork' ? 'guide' : 'repair',
            repositoryRelation: mode === 'fork' ? 'fork' : 'same-repo',
          });
          assert(path.endsWith('security-summary.md'));
          return authored;
        } };
      }, github, { repo: { owner: 'owner', repo: 'repo' }, runId: 123, payload: { repository: { id: 1 } } },
      { env: { EXPECTED_HEAD_SHA: HEAD, EXPECTED_BASE_SHA: BASE, PR_NUMBER: '17', RUNNER_TEMP: 'owned-proof',
        GITHUB_WORKSPACE: fileURLToPath(new URL('../../../../', import.meta.url)),
        COMPARISON_BASE_SHA: comparisonBase,
        SAME_REPO: String(mode !== 'fork'), PUBLICATION: mode === 'same-repair' ? 'push' : mode === 'fork' ? 'comment' : 'none',
        PATCH_SHA256,
        PUBLISHED_HEAD_SHA: mode === 'same-repair' ? '3'.repeat(40) : '' } }, {});
      if (['current', 'same-body'].includes(variant)) await run();
      else if (['missing-token', 'duplicate-token', 'unknown-token'].includes(variant)) await assert.rejects(run, /commit placeholder/);
      else if (['wrong-comparison', 'wrong-report-base', 'wrong-scope'].includes(variant)) {
        await assert.rejects(run, /Invalid canonical report identity/);
      } else await assert.rejects(run, /Stale|base changed|reviewed-head chain|per-finding commit receipt|Canonical Markdown/);
      assert.equal(writes, variant === 'current' || (variant === 'same-body' && !existing) ? 1 : 0);
    }
  }
  }
});

test('native staging consumes exact final bytes and rejects missing or subsequently changed inputs', () => {
  const root = mkdtempSync(join(tmpdir(), '.detector-cli-'));
  try {
    const current = buildScope(BASE, HEAD, 17, 'fork', 'M\0tools/wta/src/master/mod.rs\0', BASE, 'guide');
    const candidate = { ...createReportTemplate(current), summary: 'Native detector CLI fixture.' };
    const scopePath = join(root, 'scope.json');
    const reportPath = join(root, 'report.json');
    const inputs = join(root, 'inputs');
    mkdirSync(inputs);
    writeFileSync(join(root, 'security-scope.json'), JSON.stringify(current));
    writeFileSync(join(root, 'security-findings.validated.json'), JSON.stringify(candidate));
    const environment = {
      ...process.env, DETECTION_SUCCESS: 'true', DETECTION_CONCLUSION: 'success',
      GITHUB_REPOSITORY: 'owner/repo', GITHUB_RUN_ID: '123', GITHUB_RUN_ATTEMPT: '1',
      TRUSTED_SHA: BASE, EXPECTED_BASE_SHA: BASE, EXPECTED_HEAD_SHA: HEAD,
      EXPECTED_WORKFLOW_SHA: BASE,
      COMPARISON_BASE_SHA: BASE, PR_NUMBER: '17',
      SECURITY_SCOPE_FILE: 'security-scope.json',
    };
    writeFileSync(join(inputs, 'agent_output.json'), '{"items":[{"type":"noop"}]}');
    const binding = stageDetectorInputs(root, inputs, environment);
    assert.equal(readFileSync(join(inputs, 'agent_output.json'), 'utf8'), JSON.stringify(candidate));
    assert.deepEqual(verifyDetectorInputs(root, inputs, environment), binding);
    writeFileSync(join(inputs, 'agent_output.json'), `${JSON.stringify(candidate)}\n`);
    assert.throws(() => verifyDetectorInputs(root, inputs, environment), /changed before consumption/);
    unlinkSync(join(inputs, 'agent_output.json'));
    assert.throws(() => verifyDetectorInputs(root, inputs, environment));
    writeFileSync(join(inputs, 'agent_output.json'), JSON.stringify(candidate));
    writeFileSync(join(inputs, 'aw-unexpected.patch'), PATCH_TEXT);
    assert.throws(() => verifyDetectorInputs(root, inputs, environment), /unexpected detector patch input/);
    unlinkSync(join(inputs, 'aw-unexpected.patch'));
    for (const extra of [{ GITHUB_RUN_ATTEMPT: '2' }, { TRUSTED_SHA: HEAD }, { EXPECTED_HEAD_SHA: BASE }]) {
      assert.throws(() => verifyDetectorInputs(root, inputs, { ...environment, ...extra }));
    }
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
});

test('repair detector stages the actual patch bytes under the pinned aw patch consumer name', () => {
  const root = mkdtempSync(join(tmpdir(), '.detector-patch-'));
  try {
    const current = buildScope(BASE, HEAD, 17, 'same-repo', 'M\0tools/wta/src/master/mod.rs\0', BASE, 'repair');
    const candidate = { ...createReportTemplate(current), summary: 'Exact finalized patch binding.' };
    const environment = {
      GITHUB_REPOSITORY: 'owner/repo', GITHUB_RUN_ID: '123', GITHUB_RUN_ATTEMPT: '1',
      TRUSTED_SHA: BASE, EXPECTED_BASE_SHA: BASE, EXPECTED_HEAD_SHA: HEAD,
      EXPECTED_WORKFLOW_SHA: BASE,
      COMPARISON_BASE_SHA: BASE, PR_NUMBER: '17', SECURITY_SCOPE_FILE: 'security-scope.validated.json',
    };
    const inputs = join(root, 'inputs');
    mkdirSync(inputs);
    writeFileSync(join(root, environment.SECURITY_SCOPE_FILE), JSON.stringify(current));
    writeFileSync(join(root, 'security-findings.validated.json'), JSON.stringify(candidate));
    writeFileSync(join(root, 'security-repair.patch'), PATCH_TEXT);
    writeFileSync(join(inputs, 'aw-previous.patch'), 'Unrelated transport.');
    stageDetectorInputs(root, inputs, environment);
    assert.equal(readFileSync(join(inputs, 'aw-security-repair.patch'), 'utf8'), PATCH_TEXT);
    assert.throws(() => readFileSync(join(inputs, 'aw-previous.patch')));
    assert.doesNotThrow(() => verifyDetectorInputs(root, inputs, environment));
    writeFileSync(join(inputs, 'aw-security-repair.patch'), `${PATCH_TEXT}\n`);
    assert.throws(() => verifyDetectorInputs(root, inputs, environment), /changed before consumption/);
    unlinkSync(join(inputs, 'aw-security-repair.patch'));
    assert.throws(() => verifyDetectorInputs(root, inputs, environment), /changed before consumption/);
    unlinkSync(join(root, 'security-repair.patch'));
    assert.throws(() => stageDetectorInputs(root, inputs, environment));
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
});

test('analysis workers do not request unused check or security-event read scopes', () => {
  for (const name of ['ghaw-pr-security']) {
    for (const extension of ['md', 'lock.yml']) {
      const text = readFileSync(new URL(`../../../workflows/${name}.${extension}`, import.meta.url), 'utf8');
      if (extension === 'md') {
        const permissions = text.match(/^permissions:\r?\n((?:  .*\r?\n)+)/m)?.[1];
        assert(permissions, `${name}.${extension} permissions`);
        assert(!/^\s+(?:checks|security-events):/m.test(permissions), `${name}.${extension} unused read scopes`);
      } else {
        assert.match(text, /^permissions: \{\}/m, 'compiled workflow defaults deny all');
        const agent = text.split('\n  agent:')[1]?.split(/\r?\n  [a-z_]+:/)[0];
        assert(agent, 'compiled agent job');
        const agentPermissions = agent.match(/^    permissions:\r?\n((?:      .*\r?\n)+)/m)?.[1] ?? '';
        assert(!/^\s+(?:checks|security-events):/m.test(agentPermissions), 'compiled analysis token');
      }
    }
  }
});

test('all trusted materialization and reconstruction workflows disable ambient replacement refs', () => {
  for (const name of [
    'ghaw-pr-security.md',
    'ghaw-pr-security.lock.yml',
    'ghaw-pr-security-controller.yml',
  ]) {
    const text = readFileSync(new URL(`../../../workflows/${name}`, import.meta.url), 'utf8');
    assert.match(text, /^env:\r?\n  GIT_NO_REPLACE_OBJECTS: ['"]1['"]/m, name);
  }
});

test('pinned actual preparation and installer assets match the trusted detector hook contract',
  { skip: !process.env.SECURITY_PINNED_GHAW_RUNTIME }, () => {
    const source = process.env.SECURITY_PINNED_GHAW_RUNTIME;
    for (const [name, expected] of [
      ['prepare_threat_detection_files.sh', PREPARE_SHA256], ['install_threat_detect_binary.sh', INSTALL_SHA256],
    ]) assert.equal(createHash('sha256').update(readFileSync(join(source, 'setup', 'sh', name))).digest('hex'), expected);
    const prepare = readFileSync(join(source, 'setup', 'sh', 'prepare_threat_detection_files.sh'), 'utf8');
    assert(prepare.includes('copy_optional_file "${SOURCE_DIR}/agent_output.json"'));
    assert(prepare.includes('for artifact_pattern in aw-*.patch aw-*.bundle'));
    for (const name of ['ghaw-pr-security']) {
      const lock = readFileSync(new URL(`../../../workflows/${name}.lock.yml`, import.meta.url), 'utf8');
      const detection = lock.split('  detection:')[1].split(/\r?\n  [a-z_]+:/)[0];
      assert(detection.indexOf('id: setup') < detection.indexOf('Install trusted exact-input detector binding'));
      assert(detection.indexOf('Install trusted exact-input detector binding') < detection.indexOf('Prepare threat detection files'));
      assert(detection.indexOf('Prepare threat detection files') < detection.indexOf('Install threat-detect binary'));
      assert(detection.indexOf('Install threat-detect binary') < detection.indexOf('Execute threat detection with AWF'));
      assert(detection.indexOf('Execute threat detection with AWF') < detection.indexOf('Conclude detector for publication'));
      assert(detection.indexOf('Conclude detector for publication') < detection.indexOf('Attest original detector outcomes on host'));
      assert(detection.indexOf('Attest original detector outcomes on host') < detection.indexOf('Upload trusted host detector completion'));
      assert(detection.includes('DETECTION_EXECUTION_OUTCOME: ${{ steps.detection_agentic_execution.outcome }}'));
      assert(detection.includes('DETECTION_CONCLUSION_OUTCOME: ${{ steps.security_detector_conclusion.outcome }}'));
      assert(detection.includes('path: ${{ runner.temp }}/security-detector-host/security-detector-host.json'));
      assert(!detection.includes('--mount "${RUNNER_TEMP}/security-detector-host'));
      const hostSteps = detection.split('      - name: Conclude detector for publication')[1]
        .split('      - name: Upload threat detection artifact')[0];
      assert(!hostSteps.includes('continue-on-error'), 'host conclusion, attestation and upload failures remain fatal');
      assert(!detection.includes('--mount "${RUNNER_TEMP}:${RUNNER_TEMP}'), 'detector cannot mount the parent containing host completion');
      if (name === 'ghaw-pr-security') assert(detection.split('    steps:')[0].includes('- finalize'));
    }
  });

test('clean pinned verdict cannot hide failed execution or failed conclusion in a green API job', () => {
  const jobs = publicationJobs(false);
  assert.doesNotThrow(() => validateDetectorExecutionJobs(jobs, 123, 1));
  const detection = jobs.find(job => job.name === 'detection');
  for (const index of [0, 1, 2]) {
    for (const conclusion of ['failure', 'cancelled', 'skipped', null]) {
      const changed = jobs.map(job => job === detection ? {
        ...job, steps: job.steps.map((step, i) => i === index ? { ...step, conclusion } : step),
      } : job);
      assert.throws(() => validateDetectorExecutionJobs(changed, 123, 1), /actual successful detector/);
    }
  }
  for (const steps of [undefined, [], detection.steps.slice(1), [...detection.steps, detection.steps[0]]]) {
    assert.throws(() => validateDetectorExecutionJobs(jobs.map(job => job === detection ? { ...job, steps } : job),
      123, 1), /actual successful detector/);
  }
});

test('native host conclusion rejects exit-zero skip or warning instead of attesting a successful verdict', () => {
  assert.doesNotThrow(() => validateNativeConclusionOutput('conclusion=success\nsuccess=true\nreason=\n'));
  assert.doesNotThrow(() => validateNativeConclusionOutput('conclusion=success\r\nsuccess=true\r\nreason=\r\n'));
  for (const output of [
    '',
    'conclusion=skipped\nsuccess=true\nreason=\n',
    'conclusion=warning\nsuccess=true\nreason=agent_failure\n',
    'conclusion=failure\nsuccess=false\nreason=threat_detected\n',
    'conclusion=success\nsuccess=true\nreason=agent_failure\n',
    'conclusion=success\nsuccess=true\nreason=\nconclusion=skipped\n',
  ]) {
    assert.throws(() => validateNativeConclusionOutput(output), /must evaluate a successful verdict/);
  }
  const helper = readFileSync(new URL('../../../scripts/ghaw-pr-security/security-detector.mjs', import.meta.url), 'utf8');
  assert(helper.includes("RUN_DETECTION: 'true'"));
  assert(helper.includes('DETECTION_AGENTIC_EXECUTION_OUTCOME: process.env.DETECTION_EXECUTION_OUTCOME'));
  assert(helper.includes("GH_AW_DETECTION_CONTINUE_ON_ERROR: 'false'"));
  assert(helper.includes('GITHUB_OUTPUT: output'));
});

test('runner original failure rejects clean verdict despite post-continue-on-error REST success and forged sandbox evidence', () => {
  const root = mkdtempSync(join(tmpdir(), '.detector-host-outcomes-'));
  try {
    const host = join(root, 'host');
    const sandbox = join(root, 'sandbox');
    mkdirSync(host);
    mkdirSync(sandbox);
    const checkpoint = {
      binding: { sourceJob: 'detection', executionExitCode: 0 },
      executionOutcome: 'success', conclusionExitCode: 0,
      result: { prompt_injection: false, secret_leak: false, malicious_patch: false, reasons: [], warnings: [] },
    };
    writeFileSync(join(sandbox, 'security-consumed.json'), JSON.stringify(checkpoint));
    writeFileSync(join(sandbox, 'detection_result.json'), JSON.stringify(checkpoint.result));
    const forgedApi = publicationJobs(false);
    assert.doesNotThrow(() => validateDetectorExecutionJobs(forgedApi, 123, 1),
      'REST success can be forged and is not the original outcome authority');
    assert.throws(() => completeHostDetector(host, 'success', 'success'), /ENOENT/,
      'sandbox evidence cannot substitute for the protected host checkpoint');
    writeFileSync(join(host, 'conclusion.json'), JSON.stringify(checkpoint));
    for (const [execution, conclusion] of [
      ['failure', 'success'], ['success', 'failure'], ['cancelled', 'success'],
      ['skipped', 'success'], ['success', 'skipped'], ['', 'success'],
    ]) {
      assert.throws(() => validateOriginalOutcomes(execution, conclusion), /original detector outcomes/);
      assert.throws(() => completeHostDetector(host, execution, conclusion), /original detector outcomes/);
      assert.throws(() => readFileSync(join(host, 'security-detector-host.json')));
    }
    const completion = completeHostDetector(host, 'success', 'success');
    assert.equal(completion.executionOutcome, 'success');
    assert.equal(completion.conclusionOutcome, 'success');
    assert.notEqual(join(host, 'security-detector-host.json'), join(sandbox, 'security-consumed.json'));
    assert.throws(() => completeHostDetector(host, 'success', 'success'), /EEXIST/);
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
});

test('pinned native hooks install before inference and reject changed assets before mutation',
  { skip: !process.env.SECURITY_PINNED_GHAW_RUNTIME }, () => {
    const root = mkdtempSync(join(tmpdir(), '.detector-native-'));
    try {
      const actions = join(root, 'gh-aw', 'actions');
      const payload = join(root, 'security-payload');
      mkdirSync(actions, { recursive: true });
      mkdirSync(payload);
      const source = process.env.SECURITY_PINNED_GHAW_RUNTIME;
      const names = ['prepare_threat_detection_files.sh', 'install_threat_detect_binary.sh'];
      for (const name of names) writeFileSync(join(actions, name), readFileSync(join(source, 'setup', 'sh', name)));
      writeFileSync(join(payload, 'security-scope.json'), '{}');
      writeFileSync(join(payload, 'security-findings.validated.json'), '{}');
      const invoke = () => spawnSync(process.execPath, [
        fileURLToPath(new URL('../../../scripts/ghaw-pr-security/security-detector.mjs', import.meta.url)), 'prepare',
      ], { env: { ...process.env, RUNNER_TEMP: root, GITHUB_PATH: join(root, 'github-path'),
        SECURITY_SCOPE_FILE: 'security-scope.json' }, encoding: 'utf8', timeout: 30_000 });
      const original = readFileSync(join(actions, names[1]));
      writeFileSync(join(actions, names[1]), `${original.toString()}\nChanged asset.`);
      assert.notEqual(invoke().status, 0);
      assert.equal(createHash('sha256').update(readFileSync(join(actions, names[0]))).digest('hex'), PREPARE_SHA256);
      assert.throws(() => readFileSync(join(root, 'gh-aw', 'security-detector-native', 'security-detector.mjs')));
      writeFileSync(join(actions, names[1]), original);
      const result = invoke();
      assert.equal(result.status, 0, result.stderr);
      assert.deepEqual(readFileSync(join(root, 'gh-aw', 'security-detector-native', 'security-review.mjs')),
        readFileSync(new URL('./security-review.mjs', import.meta.url)));
      assert(readFileSync(join(actions, names[0]), 'utf8').includes('security-detector.mjs" stage'));
      assert(readFileSync(join(actions, names[1]), 'utf8').includes('security-detector.mjs" install-wrapper'));
      assert(readFileSync(join(root, 'github-path'), 'utf8').includes(join(root, 'gh-aw', 'bin')));
      assert.equal(readFileSync(join(root, 'gh-aw', 'security-payload', 'security-findings.validated.json'), 'utf8'), '{}');
    } finally {
      rmSync(root, { recursive: true, force: true });
    }
  });

test('publication branches preserve fork guidance, same-repo repairs and no-patch no-op', () => {
  const input = { repositoryRelation: 'same-repo', mode: 'repair', findings: [], patch: [] };
  assert.equal(publicationDecision(input), 'none');
  input.findings = [{ severity: 'high', fixDisposition: { state: 'proposed' } }];
  input.patch = [{ path: 'tools/wta/src/routing.rs' }];
  assert.equal(publicationDecision(input), 'push');
  input.findings.push({ severity: 'high', fixDisposition: { state: 'blocked' } });
  assert.equal(publicationDecision(input), 'none', 'unresolved HIGH cannot be hidden by a source-approved proposal');
  input.findings.pop();
  input.findings[0].fixDisposition.state = 'fixed';
  assert.equal(publicationDecision(input), 'none');
  input.findings[0].fixDisposition.state = 'blocked';
  assert.equal(publicationDecision(input), 'none');
  input.repositoryRelation = 'fork';
  input.mode = 'guide';
  input.patch = [];
  assert.equal(publicationDecision(input), 'comment');
  input.findings[0].severity = 'medium';
  assert.equal(publicationDecision(input), 'comment');
  input.findings = [];
  assert.equal(publicationDecision(input), 'none');
});

test('publication rejects wrong run, revision, source job, attempt and detector without requiring a runtime job', () => {
  for (const sameRepo of [true]) {
    const identity = { repository: 'owner/repo', runId: '123', expectedWorkflowSha: BASE, sameRepo, dispatchId: 'fixed-dispatch' };
    const run = {
      id: 123, repository: { full_name: 'owner/repo' }, head_sha: BASE, run_attempt: 1,
      path: '.github/workflows/ghaw-pr-security.lock.yml',
      event: 'workflow_dispatch', display_title: 'Security Repair fixed-dispatch',
      status: 'completed', conclusion: 'success',
    };
    const jobs = publicationJobs(sameRepo);
    assert.doesNotThrow(() => validatePublicationRun(run, jobs, identity));
    for (const sameRepo of [false, undefined, 'true']) {
      assert.throws(() => validatePublicationRun(run, jobs, { ...identity, sameRepo }), /same-repository PR/);
    }
    for (const [key, value] of Object.entries({
      id: 124, head_sha: HEAD, path: '.github/workflows/other.yml', event: 'push',
      display_title: 'forged fixed-dispatch', conclusion: 'failure', status: 'in_progress',
    })) assert.throws(() => validatePublicationRun({ ...run, [key]: value }, jobs, identity));
    for (const job of jobs) {
      for (const extra of [{ run_id: 124 }, { run_attempt: 2 }, { conclusion: 'skipped' }, { conclusion: 'failure' }]) {
        assert.throws(() => validatePublicationRun(run, jobs.map(item => item === job ? { ...item, ...extra } : item), identity));
      }
    }
    assert.throws(() => validatePublicationRun(run, jobs.slice(1), identity));
    assert.throws(() => validatePublicationRun(run, [...jobs, jobs[0]], identity));
    const gate = jobs.find(job => job.name === 'publication_gate');
    for (const steps of [undefined, [], gate.steps.slice(1), [...gate.steps, gate.steps[0]],
      gate.steps.map(step => ({ ...step, conclusion: 'skipped' })),
      gate.steps.map(step => ({ ...step, conclusion: 'failure' }))]) {
      assert.throws(() => validatePublicationRun(run, jobs.map(job => job === gate ? { ...job, steps } : job), identity), /native detector/);
    }
  }
});

function ciFixture() {
  const identity = { repository: 'owner/repo', repositoryId: 42, runId: '91', runAttempt: 2,
    headSha: HEAD, prNumber: 17, baseSha: BASE, headRef: 'topic', defaultBranch: 'main' };
  const run = { id: 91, run_number: 14, run_attempt: 2, created_at: '2026-12-01T10:00:00Z',
    repository: { id: 42, full_name: 'owner/repo' },
    head_repository: { id: 42, full_name: 'owner/repo' }, head_sha: HEAD, head_branch: 'topic',
    path: '.github/workflows/pr-ci.yml', name: 'PR CI',
    workflow_id: 7, event: 'pull_request', status: 'completed', conclusion: 'success' };
  const pull = { number: 17, state: 'open', created_at: '2026-12-01T09:00:00Z', head: { sha: HEAD, ref: 'topic',
    repo: { id: 42, full_name: 'owner/repo' } },
    base: { sha: BASE, ref: 'main', repo: { id: 42, full_name: 'owner/repo' } } };
  const artifacts = ['cpp', 'rust'].map((language, index) => ({ id: 100 + index,
    name: `ci-security-${language}-91-2`, expired: false, workflow_run: { id: 91, head_sha: HEAD } }));
  return { identity, run, pull, artifacts };
}

function ciDefinitionTree() {
  return { truncated: false, tree: CI_DEFINITION_PATHS.map(path =>
    ({ path, mode: '100644', type: 'blob', sha: '4'.repeat(40) })) };
}

test('CI admission rejects substituted orchestration and analyzer policy despite successful job metadata', () => {
  const trusted = ciDefinitionTree();
  assert.doesNotThrow(() => validateCiDefinition(structuredClone(trusted), trusted));
  for (const path of CI_DEFINITION_PATHS) {
    const changed = { ...trusted, tree: trusted.tree.map(file => file.path === path ? { ...file, sha: HEAD } : file) };
    assert.throws(() => validateCiDefinition(changed, trusted), /CI implementation differs/);
    assert.throws(() => validateCiDefinition({ ...trusted, tree: trusted.tree.filter(file => file.path !== path) }, trusted));
  }
  for (const malformed of [
    { ...trusted, tree: [...trusted.tree, trusted.tree[0]] },
    { ...trusted, tree: trusted.tree.map(file => ({ ...file, mode: '120000' })) },
    { ...trusted, tree: trusted.tree.map(file => ({ ...file, sha: 'main' })) }]) {
    assert.throws(() => validateCiDefinition(malformed, trusted), /regular-file identities/);
  }
  assert.throws(() => validateCiDefinition({ ...trusted, truncated: true }, trusted), /complete immutable trees/);
});

test('unchanged older PRs inherit trusted CI even when their comparison base lacks its files', () => {
  const older = { truncated: false, tree: [{ path: 'tools/wta/src/main.rs', type: 'blob', mode: '100644', sha: BASE }] };
  assert.doesNotThrow(() => validateCiDefinition({ ...older,
    tree: older.tree.map(file => ({ ...file, sha: HEAD })) }, older));
  assert.throws(() => validateCiDefinition(ciDefinitionTree(), older), /CI implementation differs/);
});

test('CI admission requires successful exact-head same-repo workflow and attempt, not internal job names', () => {
  const { identity, run, pull, artifacts } = ciFixture();
  assert.doesNotThrow(() => validateCiRun(run, identity));
  assert.doesNotThrow(() => validateCiPull(pull, run, identity));
  assert.equal(validateCiArtifacts(artifacts, run).length, 2);
  for (const extra of [
    { conclusion: 'failure' }, { conclusion: 'cancelled' }, { status: 'in_progress' },
    { head_sha: BASE }, { run_attempt: 3 }, { path: '.github/workflows/forged.yml' },
    { name: 'another workflow' }, { event: 'push' }, { id: 92 },
    { path: '.github/workflows/pr-build-security.yml', name: 'PR build and security analysis' },
    { repository: { id: 99, full_name: 'owner/repo' } },
    { head_repository: { id: 99, full_name: 'fork/repo' } },
  ]) assert.throws(() => validateCiRun({ ...run, ...extra }, identity));
  for (const extra of [{ runAttempt: 1 }, { repositoryId: 99 }, { headSha: BASE }]) {
    assert.throws(() => validateCiRun(run, { ...identity, ...extra }));
  }
  for (const badPull of [{ ...pull, state: 'closed' },
    { ...pull, head: { ...pull.head, sha: BASE } },
    { ...pull, head: { ...pull.head, ref: 'renamed' } },
    { ...pull, head: { ...pull.head, repo: { id: 99, full_name: 'fork/repo' } } },
    { ...pull, base: { ...pull.base, ref: 'untrusted-target' } },
    { ...pull, base: { ...pull.base, sha: HEAD } }]) {
    assert.throws(() => validateCiPull(badPull, run, identity), /CI pull request/);
  }
  for (const badArtifacts of [artifacts.slice(1), [...artifacts, artifacts[0]],
    artifacts.map(item => ({ ...item, expired: true })),
    artifacts.map(item => ({ ...item, workflow_run: { id: 91, head_sha: BASE } })),
    artifacts.map(item => ({ ...item, name: item.name.replace('-2', '-1') }))]) {
    assert.throws(() => validateCiArtifacts(badArtifacts, run));
  }
});

test('native CI verification rechecks live PR and trusted workflow before returning protected artifact identities', () => {
  const { run, pull, artifacts } = ciFixture();
  const environment = { GITHUB_REPOSITORY: 'owner/repo', GITHUB_REPOSITORY_ID: '42',
    CI_RUN_ID: '91', CI_RUN_ATTEMPT: '2', EXPECTED_HEAD_SHA: HEAD,
    PR_NUMBER: '17', EXPECTED_BASE_SHA: BASE, HEAD_REF: 'topic', EXPECTED_WORKFLOW_SHA: '3'.repeat(40) };
  const responses = {
    '': { default_branch: 'main' },
    'actions/runs/91': run,
    'actions/workflows/pr-ci.yml': { id: 7, path: run.path, state: 'active' },
    'pulls/17': pull, 'actions/runs/91/artifacts?per_page=100&page=1': { artifacts },
    [`actions/workflows/7/runs?event=pull_request&head_sha=${HEAD}&per_page=100&page=1`]: { workflow_runs: [run] },
    'issues/17/timeline?per_page=100&page=1': [],
  };
  responses[`compare/${environment.EXPECTED_WORKFLOW_SHA}...${HEAD}?per_page=1`] =
    { merge_base_commit: { sha: BASE } };
  responses[`git/trees/${HEAD}?recursive=1`] = ciDefinitionTree();
  responses[`git/trees/${BASE}?recursive=1`] = ciDefinitionTree();
  const request = endpoint => {
    assert(Object.hasOwn(responses, endpoint), endpoint);
    return responses[endpoint];
  };
  assert.deepEqual(verifyCiSecurity({ environment, request }).identity,
    { runId: '91', runAttempt: 2, headSha: HEAD });
  const replacementPull = { ...pull, number: 18, created_at: '2026-12-01T10:01:00Z' };
  responses['pulls/18'] = replacementPull;
  responses['issues/18/timeline?per_page=100&page=1'] = [];
  const verifyReplacement = () => verifyCiSecurity({ environment: { ...environment, PR_NUMBER: '18' }, request });
  assert.throws(verifyReplacement, /predates a PR lifecycle change/, 'CI for the prior PR cannot admit a newer same-head PR');
  for (const value of [undefined, 'not-a-timestamp', 0]) {
    replacementPull.created_at = value;
    assert.throws(verifyReplacement, /valid PR creation timestamp/);
  }
  replacementPull.created_at = run.created_at;
  assert.doesNotThrow(verifyReplacement, 'PR creation and CI may have the same timestamp');
  const markdown = readFileSync(new URL('../../../workflows/ghaw-pr-security.md', import.meta.url), 'utf8');
  const preInferenceStep = markdown.split('  - name: Revalidate successful exact-head CI immediately before inference')[1]
    .split('    run: |')[0];
  const inputs = { ci_run_id: '91', ci_run_attempt: '2', expected_head_sha: HEAD,
    expected_base_sha: BASE, head_ref: 'topic', pr_number: '17', expected_workflow_sha: '3'.repeat(40) };
  const stepEnvironment = { GITHUB_REPOSITORY: 'owner/repo', GITHUB_REPOSITORY_ID: '42' };
  for (const match of preInferenceStep.matchAll(/([A-Z_]+): \$\{\{ github\.event\.inputs\.([a-z_]+) \}\}/g)) {
    stepEnvironment[match[1]] = inputs[match[2]];
  }
  assert.deepEqual(verifyCiSecurity({ environment: stepEnvironment, request }).identity,
    { runId: '91', runAttempt: 2, headSha: HEAD }, 'actual pre-inference step supplies every admission binding');
  run.pull_requests = [{ number: pull.number - 1 }];
  assert.throws(() => verifyCiSecurity({ environment, request }), /different pull request/);
  run.pull_requests = [{ number: pull.number }];
  const runs = responses[`actions/workflows/7/runs?event=pull_request&head_sha=${HEAD}&per_page=100&page=1`].workflow_runs;
  for (const conclusion of [null, 'failure', 'cancelled']) {
    runs.push({ ...run, id: 92, run_number: run.run_number + 1, conclusion });
    assert.throws(() => verifyCiSecurity({ environment, request }), /newer PR CI run/);
    runs.pop();
  }
  responses['issues/17/timeline?per_page=100&page=1'] = [
    { event: 'reopened', created_at: '2026-12-01T10:01:00Z' },
  ];
  assert.throws(() => verifyCiSecurity({ environment, request }), /predates a PR lifecycle change/);
  responses['issues/17/timeline?per_page=100&page=1'] = [];
  pull.base.ref = 'untrusted-target';
  assert.throws(() => verifyCiSecurity({ environment, request }), /CI pull request/);
  pull.base.ref = 'main';
  const workflowFile = responses[`git/trees/${HEAD}?recursive=1`].tree[0];
  workflowFile.sha = BASE;
  assert.throws(() => verifyCiSecurity({ environment, request }), /CI implementation differs/);
  workflowFile.sha = '4'.repeat(40);
  responses['actions/workflows/pr-ci.yml'] = { id: 8, path: run.path, state: 'active' };
  assert.throws(() => verifyCiSecurity({ environment, request }), /source workflow/);
  responses['actions/workflows/pr-ci.yml'].id = 7;
  pull.head.sha = BASE;
  assert.throws(() => verifyCiSecurity({ environment, request }), /stale/);
});

function accessibilityCiFixture() {
  const { run, pull } = ciFixture();
  const environment = { GITHUB_REPOSITORY: 'owner/repo', GITHUB_REPOSITORY_ID: '42',
    CI_RUN_ID: '91', CI_RUN_ATTEMPT: '2', EXPECTED_HEAD_SHA: HEAD,
    PR_NUMBER: '17', EXPECTED_BASE_SHA: BASE, HEAD_REF: 'topic', EXPECTED_WORKFLOW_SHA: '3'.repeat(40) };
  const artifact = { id: 105, name: 'ci-accessibility-native-91-2', expired: false,
    workflow_run: { id: 91, head_sha: HEAD } };
  const workflow = { id: 7, path: run.path, state: 'active' };
  const producer = { name: 'native / Native accessibility / Native Axe.Windows smoke',
    run_id: 91, run_attempt: 2, head_sha: HEAD, status: 'completed', conclusion: 'success' };
  const jobsEndpoint = 'actions/runs/91/jobs?filter=all&per_page=100&page=1';
  const runsEndpoint = `actions/workflows/7/runs?event=pull_request&head_sha=${HEAD}&per_page=100&page=1`;
  const responses = {
    '': { id: 42, full_name: 'owner/repo', default_branch: 'main' },
    'actions/runs/91': run, 'actions/workflows/pr-ci.yml': workflow, 'pulls/17': pull,
    [runsEndpoint]: { workflow_runs: [run] },
    'issues/17/timeline?per_page=100&page=1': [],
    [jobsEndpoint]: { jobs: [producer] },
    'actions/runs/91/artifacts?per_page=100&page=1': { artifacts: [artifact] },
    [`compare/${environment.EXPECTED_WORKFLOW_SHA}...${HEAD}?per_page=1`]: { merge_base_commit: { sha: BASE } },
    [`git/trees/${HEAD}?recursive=1`]: ciDefinitionTree(),
    [`git/trees/${BASE}?recursive=1`]: ciDefinitionTree(),
  };
  const calls = [];
  const request = endpoint => {
    calls.push(endpoint);
    assert(Object.hasOwn(responses, endpoint), `Unexpected CI API: ${endpoint}`);
    return responses[endpoint];
  };
  return { run, pull, artifact, producer, jobsEndpoint, environment, workflow, responses, request, calls, runsEndpoint,
    verify: () => verifyCiSecurity({ environment, request,
      producerJob: producer.name,
      artifactNames: (run, job) => [`ci-accessibility-native-${run.id}-${job.run_attempt}`] }) };
}

test('accessibility reuses the full CI boundary with only the exact native producer artifact', () => {
  const f = accessibilityCiFixture();
  assert.deepEqual(f.verify().artifacts, [f.artifact]);
  assert(f.calls.includes(f.runsEndpoint), 'Native admission must request freshness.');
  assert(f.calls.includes(f.jobsEndpoint));
});

test('successful retained native producer survives unrelated failed-job reruns without relaxing current CI identity', () => {
  const f = accessibilityCiFixture();
  f.producer.run_attempt = 1;
  f.artifact.name = 'ci-accessibility-native-91-1';
  assert.deepEqual(f.verify().artifacts, [f.artifact]);
  assert.equal(f.verify().identity.runAttempt, 2);
  f.artifact.name = 'ci-accessibility-native-91-2';
  assert.throws(f.verify, /CI artifact identity/);
  f.artifact.name = 'ci-accessibility-native-91-1';
  f.environment.CI_RUN_ATTEMPT = '1';
  assert.throws(f.verify, /CI run identity/);
  f.environment.CI_RUN_ATTEMPT = '2';
  f.responses[f.runsEndpoint].workflow_runs.push({ ...f.run, id: 92, run_number: 15 });
  assert.throws(f.verify, /newer PR CI run/);
});

for (const [name, change] of [
  ['failed latest', f => { f.producer.conclusion = 'failure'; }],
  ['cancelled latest', f => { f.producer.conclusion = 'cancelled'; }],
  ['pending latest', f => { f.producer.status = 'in_progress'; }],
  ['missing producer', f => { f.responses[f.jobsEndpoint].jobs = []; }],
  ['wrong head', f => { f.producer.head_sha = BASE; }],
  ['wrong run', f => { f.producer.run_id++; }],
  ['duplicate latest', f => { f.responses[f.jobsEndpoint].jobs.push({ ...f.producer }); }],
  ['future attempt', f => { f.producer.run_attempt++; }],
  ['missing attempt', f => { delete f.producer.run_attempt; }],
  ['unsafe attempt', f => { f.producer.run_attempt = Number.MAX_SAFE_INTEGER + 1; }],
]) test(`native producer selection rejects ${name} instead of falling back to successful attempt one`, () => {
  const f = accessibilityCiFixture();
  f.responses[f.jobsEndpoint].jobs.push({ ...f.producer, run_attempt: 1 });
  change(f);
  assert.throws(f.verify, /CI producer/);
});

test('native producer selection paginates all attempts and uses the unique latest producer', () => {
  const f = accessibilityCiFixture();
  f.responses[f.jobsEndpoint].jobs = Array(100).fill({ name: 'unrelated' });
  f.responses[f.jobsEndpoint.replace('&page=1', '&page=2')] = {
    jobs: [{ ...f.producer, run_attempt: 1 }, f.producer],
  };
  assert.deepEqual(f.verify().artifacts, [f.artifact]);
  f.producer.conclusion = 'failure';
  assert.throws(f.verify, /CI producer/);
});

for (const [status, conclusion] of [
  ['requested', null], ['queued', null], ['in_progress', null],
  ['completed', 'cancelled'], ['completed', 'failure'], ['completed', 'success'],
]) test(`new same-head CI ${status}/${conclusion} supersedes a successful old native run`, () => {
  const f = accessibilityCiFixture();
  f.responses[f.runsEndpoint].workflow_runs = [
    { ...f.run, id: 1, run_number: 15, status, conclusion },
  ];
  assert.throws(f.verify, /newer PR CI run/);
});

test('native CI freshness uses workflow-scoped run numbers, not IDs, listing order or unrelated source identity', () => {
  for (const change of [
    { workflow_id: 8 }, { path: '.github/workflows/other.yml' }, { event: 'push' },
    { repository: { id: 43 } }, { head_repository: { id: 43 } },
    { head_branch: 'other' }, { head_sha: BASE }, { run_number: 13 }, { run_number: 14 },
  ]) {
    const f = accessibilityCiFixture();
    f.responses[f.runsEndpoint].workflow_runs = [{ ...f.run, id: 9999, run_number: 15, ...change }];
    assert.deepEqual(f.verify().identity, { runId: '91', runAttempt: 2, headSha: HEAD });
  }
});

test('native CI freshness and artifact lookup paginate without losing later negative controls', () => {
  const f = accessibilityCiFixture();
  f.responses[f.runsEndpoint].workflow_runs = Array(100).fill(f.run);
  f.responses[f.runsEndpoint.replace('&page=1', '&page=2')] = {
    workflow_runs: [{ ...f.run, id: 92, run_number: 15, status: 'queued', conclusion: null }],
  };
  assert.throws(f.verify, /newer PR CI run/);
  f.responses[f.runsEndpoint.replace('&page=1', '&page=2')].workflow_runs = [];
  const artifactsEndpoint = 'actions/runs/91/artifacts?per_page=100&page=1';
  f.responses[artifactsEndpoint].artifacts = Array(100).fill({ name: 'unrelated' });
  f.responses[artifactsEndpoint.replace('&page=1', '&page=2')] = { artifacts: [f.artifact] };
  assert.deepEqual(f.verify().artifacts, [f.artifact]);
  f.responses[artifactsEndpoint].artifacts[0] = f.artifact;
  assert.throws(f.verify, /ambiguous/);
});

for (const [name, change, error] of [
  ['pending run', f => { f.run.status = 'in_progress'; f.run.conclusion = null; }, /CI run identity/],
  ['cancelled run', f => { f.run.conclusion = 'cancelled'; }, /CI run identity/],
  ['failed run', f => { f.run.conclusion = 'failure'; }, /CI run identity/],
  ['new attempt', f => { f.run.run_attempt++; }, /CI run identity/],
  ['wrong workflow ID', f => { f.run.workflow_id++; }, /source workflow/],
  ['inactive workflow', f => { f.workflow.state = 'disabled_manually'; }, /source workflow/],
  ['wrong workflow path', f => { f.run.path = '.github/workflows/other.yml'; }, /CI run identity/],
  ['manual run', f => { f.run.event = 'workflow_dispatch'; }, /CI run identity/],
  ['push run', f => { f.run.event = 'push'; }, /CI run identity/],
  ['merge SHA', f => { f.run.head_sha = BASE; }, /CI run identity/],
  ['foreign repository', f => { f.run.repository.id++; }, /CI run identity/],
  ['fork repository', f => { f.run.head_repository.id++; }, /CI run identity/],
  ['live head advanced', f => { f.pull.head.sha = BASE; }, /CI pull request/],
  ['live base advanced', f => { f.pull.base.sha = HEAD; }, /CI pull request/],
  ['live branch renamed', f => { f.pull.head.ref = 'renamed'; }, /CI pull request/],
  ['closed PR', f => { f.pull.state = 'closed'; }, /CI pull request/],
  ['nondefault target', f => { f.pull.base.ref = 'release'; }, /CI pull request/],
  ['changed CI definition', f => { f.responses[`git/trees/${HEAD}?recursive=1`].tree[0].sha = HEAD; }, /CI implementation differs/],
  ['changed native CI definition', f => {
    f.responses[`git/trees/${HEAD}?recursive=1`].tree.find(file =>
      file.path === '.github/workflows/native-accessibility.yml').sha = HEAD;
  }, /CI implementation differs/],
  ['truncated provenance', f => { f.responses[`git/trees/${HEAD}?recursive=1`].truncated = true; }, /complete immutable trees/],
  ['missing run number', f => { delete f.run.run_number; }, /freshness/],
  ['missing artifact', f => { f.responses['actions/runs/91/artifacts?per_page=100&page=1'].artifacts = []; }, /CI artifact identity/],
  ['duplicate artifact', f => { f.responses['actions/runs/91/artifacts?per_page=100&page=1'].artifacts.push(f.artifact); }, /CI artifact identity/],
  ['expired artifact', f => { f.artifact.expired = true; }, /CI artifact identity/],
  ['stale artifact attempt', f => { f.artifact.name = 'ci-accessibility-native-91-1'; }, /CI artifact identity/],
  ['wrong artifact run', f => { f.artifact.workflow_run.id++; }, /CI artifact identity/],
  ['wrong artifact head', f => { f.artifact.workflow_run.head_sha = BASE; }, /CI artifact identity/],
  ['invalid artifact ID', f => { f.artifact.id = 0; }, /CI artifact identity/],
  ['malformed run list', f => { f.responses[f.runsEndpoint].workflow_runs = null; }, /invalid CI API list/],
]) test(`shared native admission rejects ${name}`, () => {
  const f = accessibilityCiFixture();
  change(f);
  assert.throws(f.verify, error);
});

function accessibilityScript(file, marker) {
  const text = readFileSync(new URL(`../../../workflows/${file}`, import.meta.url), 'utf8').replace(/\r\n/g, '\n');
  const block = text.split(marker)[1]?.split('          script: |\n')[1];
  assert(block, `Missing workflow script: ${marker}`);
  const lines = block.split('\n');
  const end = lines.findIndex(line => line.trim() && !line.startsWith('            '));
  return lines.slice(0, end === -1 ? lines.length : end).map(line => line.slice(12)).join('\n');
}

const executeAccessibilityScript = script => new (Object.getPrototypeOf(async function () {}).constructor)(
  'github', 'context', 'process', 'core', 'require', script);
const workflowRequire = createRequire(import.meta.url);
const workspace = fileURLToPath(new URL('../../../../', import.meta.url));

test('native CI skips only a complete immutable comparison of known non-code paths', async () => {
  const script = accessibilityScript('pr-ci-native.yml', '      - name: Classify the immutable PR comparison');
  const execute = executeAccessibilityScript(script);
  const file = (filename, status = 'modified', previous_filename) => ({ filename, status, previous_filename });
  const docs = [file('README.md'), file('doc/specs/architecture.svg')];
  const githubOnly = [
    'agents/ghaw-rsi.agent.md', 'instructions/example.instructions.md', 'skills/example/scripts/test.mjs',
    'actions/spelling/expect.txt', 'PULL_REQUEST_TEMPLATE.md', 'copilot-instructions.md', 'workflows/ghaw-pr-performance.md',
    'workflows/ensure-localization-extra.md', 'workflows/ghaw-pr-security.lock.yml', 'workflows/shared/review-evidence.md',
  ].map(path => file(`.github/${path}`));
  for (const [name, files, skip, options = {}] of [
    ['docs', docs, true], ['GitHub-only', githubOnly, true], ['mixed non-code', [...docs, ...githubOnly], true],
    ['non-code rename', [file('README.md', 'renamed', 'OLD.md')], true],
    ['rename out of code', [file('doc/old.cpp', 'renamed', 'src/old.cpp')], false],
    ['rename into code', [file('src/new.cpp', 'renamed', 'doc/old.cpp')], false],
    ['missing rename source', [file('README.md', 'renamed')], false],
    ['unknown status', [file('README.md', 'unknown')], false],
    ['empty diff', [], false], ['missing diff', undefined, false],
    ['possibly truncated diff', Array.from({ length: 300 }, (_, i) => file(`doc/${i}.md`)), false],
    ['API error', docs, false, { failure: true }], ['wrong base SHA', docs, false, { base: HEAD }],
    ['release PR', docs, false, { target: 'release' }], ['push', docs, false, { event: 'push' }],
    ['manual dispatch', docs, false, { event: 'workflow_dispatch' }],
    ...[
      'src/README.md', 'tools/wta/README.md', 'installer/a', 'build/a', 'dep/a', 'oss/a', 'res/a',
      '.cargo/a', 'test/a', 'doc/Build.props', '.github/skills/a/Build.targets', 'a.slnx', 'doc/NuGet.Config',
      'vcpkg.json', 'dirs', 'unknown.txt', '.github/actions/other/action.yml', '.github/workflows/pr-ci.yml',
      '.github/workflows/pr-ci-native.yml', '.github/workflows/pr-ci-extra.lock.yml',
      '.github/workflows/native-accessibility.yml', 'doc/../src/a.md', 'doc\\README.md',
    ].map(path => [path, [...docs, file(path)], false]),
  ]) {
    const output = {}, calls = [];
    await execute({ rest: { repos: { compareCommits: async args => {
      calls.push(args);
      if (options.failure) throw Error('compare failed');
      return { data: { base_commit: { sha: options.base ?? BASE }, merge_base_commit: { sha: BASE },
        status: 'ahead', files } };
    } } } }, {
      eventName: options.event ?? 'pull_request', repo: { owner: 'owner', repo: 'repo' },
      payload: { pull_request: { base: { sha: BASE, ref: options.target ?? 'main' }, head: { sha: HEAD } },
        repository: { default_branch: 'main' } },
    }, {}, { setOutput: (key, value) => { output[key] = value; }, warning: () => {} });
    assert.deepEqual(calls, options.event ? [] : [{ owner: 'owner', repo: 'repo', base: BASE, head: HEAD, per_page: 1 }]);
    assert.equal(output.skip_builds, skip ? 'true' : undefined, name);
    if (skip) assert.equal(output.comparison_base_sha, BASE, name);
  }
});

const CI_MERGE = '4'.repeat(40);
function markNativeSkip(run) {
  run.referenced_workflows = [{
    path: 'owner/repo/.github/workflows/pr-ci-native.yml@refs/pull/17/merge', sha: CI_MERGE,
  }];
  return ['native / performance-scope', 'native / C++ build', 'native / C++ unit tests', 'native / Rust build and unit tests']
    .map((name, i) => ({ name, run_id: run.id, run_attempt: run.run_attempt, status: 'completed',
      conclusion: i === 0 ? 'success' : 'skipped', steps: i === 0 ?
        ['Confirm default-target CI origin', 'Confirm builds not required']
          .map(name => ({ name, status: 'completed', conclusion: 'success' })) : [] }));
}
const mockMerge = async () => ({ data: { sha: CI_MERGE, parents: [{ sha: BASE }, { sha: HEAD }] } });

test('accessibility controller executes relevance before dispatch and sends only immutable current PR identity', async () => {
  const script = accessibilityScript('ghaw-pr-accessibility-controller.yml', '      - name: Admit and dispatch current relevant CI');
  for (const [name, mutate, count, failure] of [
    ['current relevant PR', () => {}, 1],
    ['unrelated change', f => { f.files = [{ filename: 'README.md' }]; }, 0],
    ['verified CI skip for GitHub path', f => {
      f.files = [{ filename: '.github/agents/ghaw-rsi.agent.md' }];
      f.jobs = markNativeSkip(f.run);
    }, 0],
    ['relevant rename origin', f => { f.files = [{ filename: 'archive/old.txt', previous_filename: 'src/cascadia/TerminalApp/Tab.cpp' }]; }, 1],
    ['truncated file list', f => { f.files = Array(3000).fill({ filename: 'README.md' }); }, 1],
    ['draft PR', f => { f.pull.draft = true; }, 0],
    ['advanced live PR', f => { f.pull.head.sha = BASE; }, 0, /CI pull request/],
    ['retargeted live PR', f => { f.pull.base.ref = 'release'; }, 0, /CI pull request/],
    ['ambiguous PR association', f => { f.associated.push(structuredClone(f.pull)); }, 0, /one current/],
    ['absent PR association', f => { f.associated = []; }, 0, /one current/],
    ['fork association', f => { f.associated[0].head.repo.id++; }, 0, /one current/],
    ['stale webhook attempt', f => { f.run.run_attempt++; }, 0, /CI run identity/],
    ['duplicate CI review', f => { f.reviews = [{ display_title: 'Accessibility CI 91-2' }]; }, 0],
    ['earlier attempt review', f => { f.reviews = [{ display_title: 'Accessibility CI 91-1' }]; }, 1],
  ]) {
    const f = accessibilityCiFixture(), dispatched = [];
    f.associated = [structuredClone(f.pull)];
    f.files = [{ filename: 'src/cascadia/TerminalApp/Tab.cpp' }];
    f.reviews = [];
    f.jobs = [];
    const context = { repo: { owner: 'owner', repo: 'repo' },
      payload: { workflow_run: structuredClone(f.run), repository: f.responses[''] } };
    mutate(f);
    const github = { rest: { actions: {
      getWorkflowRun: async () => ({ data: f.run }),
      listJobsForWorkflowRun: 'jobs',
      listWorkflowRuns: 'reviews',
      createWorkflowDispatch: async value => dispatched.push(value),
    }, repos: { listPullRequestsAssociatedWithCommit: 'associated' },
    git: { getCommit: mockMerge, getTree: async () => ({ data: ciDefinitionTree() }) },
    pulls: { get: async () => ({ data: f.pull }), listFiles: 'files' } },
    paginate: async method => {
      assert(['associated', 'files', 'jobs', 'reviews'].includes(method));
      return f[method];
    } };
    const run = executeAccessibilityScript(script)(github, context,
      { env: { GITHUB_WORKSPACE: workspace, TRUSTED_SHA: '3'.repeat(40) } }, {}, workflowRequire);
    if (failure) await assert.rejects(run, failure, name);
    else await run;
    assert.equal(dispatched.length, count, name);
    if (count) {
      const dispatch = dispatched[0];
      assert.equal(dispatch.ref, 'main');
      assert.equal(dispatch.workflow_id, 'ghaw-pr-accessibility.lock.yml');
      assert.deepEqual(Object.keys(dispatch.inputs).sort(),
        ['aw_context', 'ci_run_attempt', 'ci_run_id', 'expected_workflow_sha', 'pull_request']);
      assert.equal(dispatch.inputs.ci_run_attempt, '2');
      assert.equal(JSON.parse(dispatch.inputs.pull_request).head.sha, HEAD);
      assert(!Object.hasOwn(JSON.parse(dispatch.inputs.pull_request), 'body'));
    }
  }
});

test('worker entry executes default-branch, draft, typed retarget provenance and relevance controls around shared CI admission', async t => {
  const script = accessibilityScript('ghaw-pr-accessibility.md', '      - name: Validate shared CI identity before model entry');
  for (const [name, mutate, applicable, failure] of [
    ['current relevant PR', () => {}, 'true'],
    ['irrelevant PR', f => { f.files = [{ filename: 'README.md' }]; }, 'false'],
    ['relevant rename origin', f => { f.files = [{ filename: 'old.txt', previous_filename: 'src/cascadia/TerminalApp/Tab.cpp' }]; }, 'true'],
    ['file list limit', f => { f.files = Array(3000).fill({ filename: 'README.md' }); }, 'true'],
    ['candidate worker ref', f => { f.context.ref = 'refs/heads/topic'; }, undefined, /Untrusted worker/],
    ['wrong trusted revision', f => { f.environment.REQUESTED_WORKFLOW_SHA = HEAD; }, undefined, /Untrusted worker/],
    ['wrong publication context', f => { f.context.payload.inputs.aw_context = '{}'; }, undefined, /publication context/],
    ['draft PR', f => { f.pull.draft = true; }, undefined, /Draft/],
    ['retarget event', f => { f.events.nodes = [{ __typename: 'BaseRefChangedEvent' }]; }, undefined, /provenance/],
    ['force-pushed base event', f => { f.events.nodes = [{ __typename: 'BaseRefForcePushedEvent' }]; }, undefined, /provenance/],
    ['incomplete timeline', f => { f.events.pageInfo.hasNextPage = true; }, undefined, /provenance/],
    ['unavailable timeline', f => { f.events = null; }, undefined, /provenance/],
  ]) await t.test(name, async t => {
    const f = accessibilityCiFixture(), outputs = {};
    f.context = { repo: { owner: 'owner', repo: 'repo' }, ref: 'refs/heads/main',
      payload: { inputs: { aw_context: JSON.stringify({ item_type: 'pull_request',
        item_number: 17, repo: 'owner/repo', head_sha: HEAD, base_sha: BASE }) } } };
    f.files = [{ filename: 'src/cascadia/TerminalApp/Tab.cpp' }];
    f.events = { nodes: [], pageInfo: { hasNextPage: false } };
    Object.assign(f.environment, { REQUESTED_WORKFLOW_SHA: f.environment.EXPECTED_WORKFLOW_SHA,
      GITHUB_WORKSPACE: workspace });
    mutate(f);
    const github = { rest: { repos: { get: async () => ({ data: f.responses[''] }) },
      pulls: { get: async () => ({ data: f.pull }), listFiles: 'files' },
      issues: { listComments: 'comments' } },
    graphql: async query => {
      assert(query.includes('itemTypes:[BASE_REF_CHANGED_EVENT,BASE_REF_FORCE_PUSHED_EVENT]'));
      return { repository: { pullRequest: { timelineItems: f.events } } };
    },
    paginate: async method => {
      if (method === 'comments') return [];
      assert.equal(method, 'files');
      return f.files;
    } };
    const previous = Object.fromEntries(Object.keys(f.environment).map(key => [key, process.env[key]]));
    const command = t.mock.method(childProcess, 'execFileSync', (program, args) => {
      if (program === 'git') {
        if (args[0] === '--no-replace-objects') {
          assert.deepEqual(args.slice(1), ['merge-base', BASE, HEAD]);
          return `${BASE}\n`;
        }
        assert.deepEqual(args.slice(-3), ['origin', HEAD, BASE]);
        return Buffer.alloc(0);
      }
      assert.equal(program, 'gh');
      assert.equal(args[0], 'api');
      const root = '/repos/owner/repo';
      assert(args[1] === root || args[1].startsWith(`${root}/`));
      return JSON.stringify(f.request(args[1].slice(root.length).replace(/^\//, '')));
    });
    Object.assign(process.env, f.environment);
    syncBuiltinESMExports();
    try {
      const run = executeAccessibilityScript(script)(github, f.context, { env: f.environment },
        { info: () => {}, setOutput: (key, value) => { outputs[key] = value; } }, workflowRequire);
      if (failure) await assert.rejects(run, failure);
      else await run;
      assert.equal(outputs.applicable, applicable);
      if (applicable === 'true') {
        assert.equal(outputs.comparison_base_sha, BASE);
        assert.equal(outputs.mode, 'full');
        assert.equal(outputs.triage_mode, 'full');
      }
    } finally {
      for (const [key, value] of Object.entries(previous)) {
        if (value === undefined) delete process.env[key];
        else process.env[key] = value;
      }
      command.mock.restore();
      syncBuiltinESMExports();
    }
  });
});

test('accessibility checkpoints require confirmed repair delivery or successful report-only review', async () => {
  const script = accessibilityScript('ghaw-pr-accessibility.md',
    '      - name: Upsert current accessibility checkpoints after publication');
  const pushed = '5'.repeat(40);
  for (const [success, requested, receipt, visible, count] of [
    [false, true, '', HEAD, 0],
    [true, true, '', HEAD, 0],
    [true, false, '', HEAD, 1],
    [true, true, pushed, pushed, 1],
  ]) {
    const writes = [];
    const github = { paginate: async () => [], rest: {
      issues: { createComment: async request => writes.push(request) },
      pulls: { get: async () => ({ data: { state: 'open', draft: false,
        head: { sha: visible }, base: { sha: BASE } } }) },
    } };
    const context = { repo: { owner: 'owner', repo: 'repo' }, runId: 123 };
    const env = { GITHUB_WORKSPACE: workspace, PR_NUMBER: '17', EXPECTED_HEAD_SHA: HEAD,
      EXPECTED_BASE_SHA: BASE, COMPARISON_BASE_SHA: BASE, PUBLISH_DEEP: String(success),
      PUSH_REQUESTED: String(requested), PUSHED_SHA: receipt, DEEP_MODE: 'delta' };
    const require = module => module === 'node:fs' ? {
      lstatSync: () => ({ isFile: () => true, size: 12 }),
      readFileSync: path => path.endsWith('final.json') ? '{"findings":[]}' : 'Deep review',
    } : workflowRequire(module);
    await executeAccessibilityScript(script)(github, context, { env }, {}, require);
    assert.equal(writes.length, count);
    if (count) assert.match(writes[0].body, new RegExp(`<!-- reviewed-head: ${HEAD} -->`));
  }
});

test('publication native API adapter reaches CI validation through the canonical repository endpoint', t => {
  const { run } = ciFixture();
  const environment = { GITHUB_REPOSITORY: 'owner/repo', GITHUB_REPOSITORY_ID: '42',
    PR_NUMBER: '17', RUN_ID: '123', EXPECTED_HEAD_SHA: HEAD, EXPECTED_BASE_SHA: BASE,
    EXPECTED_WORKFLOW_SHA: '3'.repeat(40), SAME_REPO: 'true', HEAD_REF: 'topic',
    CI_RUN_ID: '91', CI_RUN_ATTEMPT: '2' };
  const responses = {
    '/repos/owner/repo': { default_branch: 'main' },
    '/repos/owner/repo/actions/runs/91': { ...run, conclusion: 'failure' },
  };
  const requests = [];
  const command = t.mock.method(childProcess, 'execFileSync', (program, args) => {
    assert.equal(program, 'gh');
    assert.equal(args[0], 'api');
    requests.push(args[1]);
    if (!Object.hasOwn(responses, args[1])) throw new Error('GitHub API endpoint not found');
    return JSON.stringify(responses[args[1]]);
  });
  syncBuiltinESMExports();
  try {
    assert.throws(() => preparePublication({ environment }), /CI run identity or successful conclusion is invalid/);
    assert.deepEqual(requests, Object.keys(responses));
  } finally {
    command.mock.restore();
    syncBuiltinESMExports();
  }
});

test('actual controller admission uses trusted commit association when workflow_run pull_requests is empty', async () => {
  const controller = readFileSync(new URL('../../../workflows/ghaw-pr-security-controller.yml', import.meta.url), 'utf8');
  const script = controller.split('      - name: Admit only successful matching current PR build CI')[1]
    .split('          script: |')[1].split('\n      - name:')[0];
  const execute = new (Object.getPrototypeOf(async function () {}).constructor)(
    'github', 'context', 'core', 'process', 'require', script);
  for (const variant of ['current', 'confirmed-skip', 'jobs-unavailable', 'ambiguous', 'stale-pr', 'failed', 'replayed', 'controller-retry', 'wrong-workflow', 'fork',
    'no-op-builds', 'changed-test-runner', 'changed-analyzer-policy', 'missing-trusted-revision', 'older-pr', 'untrusted-target']) {
    const { run, pull } = ciFixture();
    const jobs = variant === 'confirmed-skip' ? markNativeSkip(run) : [];
    const source = structuredClone(run);
    source.pull_requests = [];
    if (variant === 'failed') run.conclusion = 'failure';
    if (variant === 'replayed') run.run_attempt = 3;
    if (variant === 'wrong-workflow') run.workflow_id = 8;
    if (variant === 'fork') run.head_repository.id = 99;
    if (variant === 'stale-pr') pull.head.sha = BASE;
    if (variant === 'untrusted-target') pull.base.ref = 'untrusted-target';
    const associated = [{ ...pull, head: { ...pull.head, sha: HEAD } }];
    if (variant === 'ambiguous') associated.push({ ...associated[0], number: 18 });
    const github = { rest: { actions: {
      getWorkflowRun: async () => ({ data: run }),
      listJobsForWorkflowRun: 'jobs',
      getWorkflow: async () => ({ data: { id: 7, path: run.path, state: 'active' } }),
    }, repos: { listPullRequestsAssociatedWithCommit: 'associated',
      compareCommits: async ({ base, head }) => {
        assert.equal(base, '3'.repeat(40));
        assert.equal(head, HEAD);
        return { data: { merge_base_commit: { sha: BASE } } };
      } },
    git: { getCommit: mockMerge, getTree: async ({ tree_sha }) => {
      const tree = variant === 'older-pr' ? { truncated: false, tree: [] } : ciDefinitionTree();
      for (const file of tree.tree) {
        const path = file.path;
        const substituted = tree_sha === HEAD && (
          (variant === 'no-op-builds' && path === '.github/workflows/pr-ci.yml') ||
          (variant === 'changed-test-runner' && path === 'build/scripts/Run-Tests.ps1') ||
          (variant === 'changed-analyzer-policy' && path === 'build/config/codeql-accepted-warnings.json'));
        if (substituted) file.sha = BASE;
      }
      return { data: tree };
    } },
    pulls: { get: async () => ({ data: pull }) } },
    paginate: async method => {
      if (method === 'jobs' && variant === 'jobs-unavailable') throw Error('jobs API unavailable');
      return method === 'jobs' ? jobs : associated;
    } };
    const output = {};
    const invoke = () => execute(github, { repo: { owner: 'owner', repo: 'repo' },
      runAttempt: variant === 'controller-retry' ? 2 : 1,
      payload: { workflow_run: source, repository: { id: 42, default_branch: 'main' } } },
    { setOutput: (key, value) => { output[key] = value; } },
    { env: { GITHUB_WORKSPACE: fileURLToPath(new URL('../../../../', import.meta.url)),
      TRUSTED_CI_SHA: variant === 'missing-trusted-revision' ? '' : '3'.repeat(40),
      GITHUB_RUN_ATTEMPT: variant === 'controller-retry' ? '2' : '1' } },
    name => name === 'node:url' ? { pathToFileURL: value => new URL(`file:///${value.replaceAll('\\', '/')}`) } : null);
    if (['current', 'controller-retry', 'older-pr', 'confirmed-skip', 'jobs-unavailable'].includes(variant)) {
      await invoke();
      assert.equal(output.pr_number, '17');
      assert.equal(output.ci_run_attempt, '2');
      assert.equal(output.base_sha, BASE);
      assert.equal(output.native_builds_skipped, String(variant === 'confirmed-skip'));
    } else {
      await assert.rejects(invoke);
      assert.deepEqual(output, {});
    }
  }
});

test('publication and detector accept old comparison base with distinct explicitly bound worker revision', () => {
  const workflow = '3'.repeat(40);
  const current = buildScope(BASE, HEAD, 17, 'same-repo', 'M\0tools/wta/src/master/mod.rs\0', BASE, 'repair');
  const candidate = { ...createReportTemplate(current), summary: 'Separate trusted worker revision.' };
  const environment = { DETECTION_SUCCESS: 'true', DETECTION_CONCLUSION: 'success',
    GITHUB_REPOSITORY: 'owner/repo', GITHUB_RUN_ID: '123', GITHUB_RUN_ATTEMPT: '1',
    TRUSTED_SHA: workflow, EXPECTED_WORKFLOW_SHA: workflow, EXPECTED_BASE_SHA: BASE,
    EXPECTED_HEAD_SHA: HEAD, COMPARISON_BASE_SHA: BASE, PR_NUMBER: '17' };
  const bytes = JSON.stringify(candidate);
  const proof = createDetectorPublicationProof(environment, current, bytes, '',
    detectorEvidence(environment, current, bytes));
  const run = { id: 123, repository: { full_name: 'owner/repo' }, head_sha: workflow,
    run_attempt: 1, path: '.github/workflows/ghaw-pr-security.lock.yml', event: 'workflow_dispatch',
    display_title: 'Security Repair fixed', status: 'completed', conclusion: 'success' };
  const identity = { repository: 'owner/repo', runId: '123', expectedWorkflowSha: workflow,
    sameRepo: true, dispatchId: 'fixed' };
  validatePublicationRun(run, publicationJobs(true), identity);
  validateDetectorPublicationProof(proof, run, current, bytes, '', 'owner/repo');
  assert.throws(() => validatePublicationRun(run, publicationJobs(true), { ...identity, expectedWorkflowSha: BASE }));
  assert.throws(() => createDetectorPublicationProof({ ...environment, EXPECTED_WORKFLOW_SHA: BASE },
    current, bytes, '', detectorEvidence(environment, current, bytes)));
  assert.throws(() => createDetectorPublicationProof({ ...environment, EXPECTED_WORKFLOW_SHA: undefined },
    current, bytes, '', detectorEvidence(environment, current, bytes)));
});

test('actual worker prepare rejects revision races and replays before CI API access or inference', () => {
  const markdown = readFileSync(new URL('../../../workflows/ghaw-pr-security.md', import.meta.url), 'utf8');
  const prefix = markdown.split('      - name: Validate immutable dispatch')[1]
    .split('        run: |')[1].split('          [ "$TARGET_REPOSITORY"')[0];
  const bash = process.platform === 'win32' ? 'C:\\Program Files\\Git\\bin\\bash.exe' : 'bash';
  const environment = { ...process.env, PR_NUMBER: '17', EXPECTED_HEAD_SHA: HEAD,
    EXPECTED_BASE_SHA: BASE, COMPARISON_BASE_SHA: BASE, GITHUB_RUN_ATTEMPT: '1',
    EXPECTED_WORKFLOW_SHA: '3'.repeat(40), TRUSTED_WORKFLOW_SHA: '3'.repeat(40) };
  const run = extra => spawnSync(bash, ['--noprofile', '--norc', '-c', prefix],
    { env: { ...environment, ...extra }, encoding: 'utf8', timeout: 10_000 });
  assert.equal(run({}).status, 0, 'old PR base does not replace the independently expected worker revision');
  for (const extra of [{ TRUSTED_WORKFLOW_SHA: BASE }, { EXPECTED_WORKFLOW_SHA: BASE },
    { EXPECTED_WORKFLOW_SHA: '' }, { GITHUB_RUN_ATTEMPT: '2' }]) {
    assert.notEqual(run(extra).status, 0);
  }
});

test('canonical handoff rematerializes no-patch reports and fails closed before outputs', () => {
  const root = mkdtempSync(join(tmpdir(), '.canonical-publication-'));
  try {
    for (const workflowSha of [BASE, '3'.repeat(40)]) {
      const sameRepo = true;
      const directory = join(root, workflowSha);
      const artifacts = join(directory, 'artifacts');
      mkdirSync(artifacts, { recursive: true });
      const current = buildScope(BASE, HEAD, 17, sameRepo ? 'same-repo' : 'fork',
        'M\0tools/wta/src/master/mod.rs\0', BASE, sameRepo ? 'repair' : 'guide');
      const candidate = { ...createReportTemplate(current), summary: 'Agent-authored review.', summaryMarkdown: SUMMARY_MD };
      const scopePath = join(directory, 'scope.json');
      writeFileSync(scopePath, JSON.stringify(current));
      writeFileSync(join(artifacts, 'security-findings.validated.json'), JSON.stringify(candidate));
      writeFileSync(join(artifacts, 'security-summary.md'), 'forged raw worker summary');
      writeFileSync(join(artifacts, 'security-status.txt'), 'forged status');
      writeFileSync(join(artifacts, 'security-repair.patch'), '');
      const detectorPath = join(directory, 'detector.json');
      writeFileSync(detectorPath, JSON.stringify(detectorProof(current, candidate, '', workflowSha)));
      const environment = {
        GITHUB_REPOSITORY: 'owner/repo', PR_NUMBER: '17', RUN_ID: '123',
        EXPECTED_HEAD_SHA: HEAD, EXPECTED_BASE_SHA: BASE, SAME_REPO: String(sameRepo),
        EXPECTED_WORKFLOW_SHA: workflowSha,
        HEAD_REF: 'branch-with-$-safe-data', DISPATCH_ID: 'fixed-dispatch', GITHUB_OUTPUT: join(directory, 'outputs'),
      };
      const run = {
        id: 123, repository: { full_name: 'owner/repo' }, head_sha: workflowSha, run_attempt: 1,
        path: '.github/workflows/ghaw-pr-security.lock.yml',
        event: 'workflow_dispatch', display_title: 'Security Repair fixed-dispatch',
        status: 'completed', conclusion: 'success',
      };
      const jobs = publicationJobs(sameRepo);
      let proofArtifacts = [detectorArtifact(workflowSha)];
      const pull = { base: { sha: BASE }, head: { sha: HEAD, ref: environment.HEAD_REF, repo: { full_name: sameRepo ? 'owner/repo' : 'fork/repo' } } };
      const request = endpoint => {
        if (endpoint === 'pulls/17') return pull;
        if (endpoint === 'actions/runs/123') return run;
        if (endpoint === 'actions/runs/123/attempts/1/jobs?per_page=100&page=1') return { jobs };
        if (endpoint === 'actions/runs/123/artifacts?per_page=100&page=1') return { artifacts: proofArtifacts };
        throw new Error(`Unexpected endpoint: ${endpoint}`);
      };
      let output = join(directory, 'rejected');
      mkdirSync(output);
      const paths = name => ({
        '--scope': scopePath, '--artifacts': artifacts, '--output': output, '--detector-proof': detectorPath,
      })[name];
      pull.head.sha = BASE;
      assert.throws(() => preparePublication({ environment, request, paths }), /stale/);
      assert.throws(() => readFileSync(environment.GITHUB_OUTPUT));
      pull.head.sha = HEAD;
      pull.base.sha = HEAD;
      assert.throws(() => preparePublication({ environment, request, paths }), /stale/);
      assert.throws(() => readFileSync(environment.GITHUB_OUTPUT));
      pull.base.sha = BASE;
      let closingReads = 0;
      const closingRequest = endpoint => endpoint === 'pulls/17'
        ? { ...pull, base: { sha: ++closingReads === 2 ? HEAD : BASE } } : request(endpoint);
      assert.throws(() => preparePublication({ environment, request: closingRequest, paths }), /stale/);
      assert.throws(() => readFileSync(environment.GITHUB_OUTPUT));
      for (const file of ['security-summary.md', 'security-repair.patch', 'security-status.txt']) {
        assert.throws(() => readFileSync(join(output, file)));
      }
      jobs[1].conclusion = 'skipped';
      assert.throws(() => preparePublication({ environment, request, paths }), /source jobs/);
      assert.throws(() => readFileSync(environment.GITHUB_OUTPUT));
      jobs[1].conclusion = 'success';
      writeFileSync(scopePath, JSON.stringify({ ...current, headSha: BASE }));
      assert.throws(() => preparePublication({ environment, request, paths }), /controller identity/);
      writeFileSync(scopePath, JSON.stringify(current));
      writeFileSync(join(artifacts, 'security-findings.validated.json'), JSON.stringify({ ...candidate, headSha: BASE }));
      assert.throws(() => preparePublication({ environment, request, paths }), /immutable scope/);
      assert.throws(() => readFileSync(environment.GITHUB_OUTPUT));
      writeFileSync(join(artifacts, 'security-findings.validated.json'), JSON.stringify(candidate));
      for (const invalid of [
        [], [detectorArtifact(), detectorArtifact()], [{ ...detectorArtifact(), expired: true }],
        [{ ...detectorArtifact(), workflow_run: { id: 124, head_sha: BASE } }],
        [{ ...detectorArtifact(), workflow_run: { id: 123, head_sha: HEAD } }],
      ]) {
        proofArtifacts = invalid;
        assert.throws(() => preparePublication({ environment, request, paths }), /detector proof artifact/);
        assert.throws(() => readFileSync(environment.GITHUB_OUTPUT));
        assert.throws(() => readFileSync(join(output, 'security-summary.md')));
      }
      proofArtifacts = [detectorArtifact(workflowSha)];
      for (const extra of [
        { detectionSuccess: false }, { detectionConclusion: 'warning' }, { runAttempt: 2 },
        { reportSha256: '0'.repeat(64) }, { sourceJob: 'agent' },
      ]) {
        writeFileSync(detectorPath, JSON.stringify({ ...detectorProof(current, candidate, '', workflowSha), ...extra }));
        assert.throws(() => preparePublication({ environment, request, paths }), /attestation/);
        assert.throws(() => readFileSync(environment.GITHUB_OUTPUT));
        assert.throws(() => readFileSync(join(output, 'security-summary.md')));
      }
      writeFileSync(detectorPath, JSON.stringify(detectorProof(current, candidate, '', workflowSha)));
      for (const bytes of ['{malformed', 'null']) {
        writeFileSync(detectorPath, bytes);
        assert.throws(() => preparePublication({ environment, request, paths }));
        assert.throws(() => readFileSync(environment.GITHUB_OUTPUT));
        assert.throws(() => readFileSync(join(output, 'security-summary.md')));
      }
      unlinkSync(detectorPath);
      assert.throws(() => preparePublication({ environment, request, paths }), /ENOENT/);
      assert.throws(() => readFileSync(environment.GITHUB_OUTPUT));
      writeFileSync(detectorPath, JSON.stringify(detectorProof(current, candidate, '', workflowSha)));
      output = join(directory, 'accepted');
      mkdirSync(output);
      preparePublication({ environment, request, paths });
      assert.equal(readFileSync(join(output, 'security-summary.md'), 'utf8'), candidate.summaryMarkdown);
      const canonicalSummary = readFileSync(join(output, 'security-summary.md'), 'utf8');
      assert(canonicalSummary.includes('| Severity | Status/Fix | Finding | Location | Evidence/Reason | Validation | Commit |'));
      assert(!canonicalSummary.includes('forged raw worker summary'));
      assert.equal(readFileSync(join(output, 'security-status.txt'), 'utf8'), sameRepo ? 'pass\n' : 'blocking\n');
      assert.deepEqual(JSON.parse(readFileSync(join(output, 'security-scope.json'), 'utf8')), current);
      assert.deepEqual(JSON.parse(readFileSync(join(output, 'security-findings.json'), 'utf8')), validateReport(candidate, current));
      assert.match(readFileSync(environment.GITHUB_OUTPUT, 'utf8'), new RegExp(`^publication=${sameRepo ? 'none' : 'comment'}\\npatch_sha256=[0-9a-f]{64}\\ndetector_attested=true\\nreview_blocking=${!sameRepo}\\n$`));
      if (sameRepo) {
        output = join(directory, 'unreported-patch');
        mkdirSync(output);
        writeFileSync(join(artifacts, 'security-repair.patch'), PATCH_TEXT);
        writeFileSync(detectorPath, JSON.stringify(detectorProof(current, candidate, PATCH_TEXT, workflowSha)));
        assert.throws(() => preparePublication({ environment, request, paths }), /unreported/);
        assert.throws(() => readFileSync(join(output, 'security-summary.md')));
      }
    }
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
});

test('full-index repair digests survive differing repository abbreviations and keep approval strict', () => {
  const root = mkdtempSync(join(tmpdir(), '.repair-diff-index-'));
  const path = 'tools/wta/src/routing.rs';
  const source = join(root, path);
  const git = args => execFileSync('git', args, { cwd: root, encoding: 'utf8', timeout: 30_000 }).trim();
  try {
    git(['init', '--quiet']);
    git(['config', 'user.name', 'Local diff fixture']);
    git(['config', 'user.email', 'fixture@example.invalid']);
    git(['config', 'core.autocrlf', 'false']);
    mkdirSync(join(root, 'tools', 'wta', 'src'), { recursive: true });
    writeFileSync(source, 'fn route() { /* owner */ }\n');
    git(['add', '.']);
    git(['commit', '--quiet', '-m', 'Fixture base']);
    const base = git(['rev-parse', 'HEAD']);
    writeFileSync(source, 'fn route() { /* bypass */ }\n');
    git(['add', '.']);
    git(['commit', '--quiet', '-m', 'Fixture head']);
    const head = git(['rev-parse', 'HEAD']);
    const raw = `M\0${path}\0`;
    const inputs = buildScope(base, head, 17, 'same-repo', raw, base, 'repair');
    const scope = buildScope(base, head, 17, 'same-repo', raw, base, 'repair', readImmutableHunks(inputs, root));
    writeFileSync(source, 'fn route() { /* bound */ }\n');
    git(['config', 'core.abbrev', '9']);
    const approved = inspectSecurityRepair(scope, root);
    assert.match(approved.patch, /index [0-9a-f]{40}\.\.[0-9a-f]{40} 100644/);
    const candidate = repairCandidate(scope, path);
    const proposal = { ...candidate, review: {
      status: 'source-pass', reviewer: 'security-repair-verifier',
      headSha: head, patchSha256: approved.patchSha256, evidence: 'Independent exact-patch fixture review.',
    } };
    for (const abbreviation of ['7', '9', '40']) {
      git(['config', 'core.abbrev', abbreviation]);
      const inspected = inspectSecurityRepair(scope, root);
      assert.equal(inspected.patch, approved.patch);
      assert.equal(inspected.patchSha256, approved.patchSha256);
      const owned = mkdtempSync(join(tmpdir(), '.repair-diff-inputs-'));
      try {
        const externalScope = join(owned, 'scope.json');
        const externalReport = join(owned, 'report.json');
        const externalOutput = join(owned, 'proposal.json');
        writeFileSync(externalScope, JSON.stringify(scope));
        writeFileSync(externalReport, JSON.stringify(proposal));
        const result = spawnSync(process.execPath, [fileURLToPath(new URL('./security-review.mjs', import.meta.url)),
          'validate-proposal', '--scope', externalScope, '--report', externalReport, '--output', externalOutput],
        { cwd: root, encoding: 'utf8', timeout: 30_000 });
        assert.equal(result.status, 0, result.stderr);
        assert.equal(JSON.parse(readFileSync(externalOutput, 'utf8')).review.patchSha256, approved.patchSha256);
      } finally {
        rmSync(owned, { recursive: true, force: true });
      }
    }
    const abbreviated = execFileSync('git', ['-c', 'core.abbrev=7', 'diff', '--binary', head], { cwd: root, encoding: 'utf8', timeout: 30_000 });
    assert.throws(() => validatePatch(proposal, [path], abbreviated, scope), /SOURCE_PASS/);
    assert.throws(() => validatePatch(proposal, [path], approved.patch.replace('bound', 'different'), scope), /SOURCE_PASS/);
    const worker = readFileSync(new URL('../../../workflows/ghaw-pr-security.md', import.meta.url), 'utf8');
    const lock = readFileSync(new URL('../../../workflows/ghaw-pr-security.lock.yml', import.meta.url), 'utf8');
    for (const text of [worker, lock]) {
      assert.equal([...text.matchAll(/git diff --no-ext-diff --no-textconv --binary --full-index HEAD > /g)].length, 3);
      assert(!text.includes('git diff --binary HEAD >'));
    }
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
});

test('compiled parity preparation retains exact approved bytes and source hashes before proposal validation', () => {
  const worker = readFileSync(new URL('../../../workflows/ghaw-pr-security.md', import.meta.url), 'utf8');
  const block = worker.match(/node --input-type=module - "\$source_workspace" "\$trusted_workspace" "\$parity" <<'NODE'\r?\n([\s\S]*?)\r?\n      NODE/);
  assert(block, 'Production parity preparation must be executable before validation');
  const script = block[1].replace(/^      /gm, '').replace("'/tmp/gh-aw/agent/security-findings.json'", 'process.argv[5]');
  const root = mkdtempSync(join(tmpdir(), '.repair-parity-'));
  try {
    const source = join(root, 'source');
    const target = join(root, 'target');
    const output = join(root, 'output');
    const reportPath = join(root, 'report.json');
    for (const directory of [source, target, output]) mkdirSync(directory);
    writeFileSync(join(source, 'routing.rs'), 'approved repair');
    writeFileSync(join(target, 'routing.rs'), 'original fixture');
    writeFileSync(join(output, 'source-pass.patch'), PATCH_TEXT);
    const report = { headSha: HEAD, review: { patchSha256: PATCH_SHA256 }, patch: [{ path: 'routing.rs' }] };
    writeFileSync(reportPath, JSON.stringify(report));
    const result = spawnSync(process.execPath, ['--input-type=module', '-', source, target, output, reportPath],
      { input: script, encoding: 'utf8', timeout: 30_000 });
    assert.equal(result.status, 0, result.stderr);
    const retained = JSON.parse(readFileSync(join(output, 'before-staging.json'), 'utf8'));
    assert.equal(retained.approvedPatchSha256, PATCH_SHA256);
    assert.equal(retained.files[0].sourceSha256, createHash('sha256').update('approved repair').digest('hex'));
    assert.equal(retained.files[0].originalTargetSha256, createHash('sha256').update('original fixture').digest('hex'));
    assert.equal(readFileSync(join(output, 'source-pass.patch'), 'utf8'), PATCH_TEXT);
    assert(worker.indexOf('before-staging.json') < worker.indexOf('node "$trusted_validator" stage-repair'));
    assert(worker.indexOf('> "$parity/reconstructed.patch"') < worker.indexOf('node "$trusted_validator" validate-proposal'));
    report.review.patchSha256 = '0'.repeat(64);
    writeFileSync(reportPath, JSON.stringify(report));
    const rejected = spawnSync(process.execPath, ['--input-type=module', '-', source, target, output, reportPath],
      { input: script, encoding: 'utf8', timeout: 30_000 });
    assert.notEqual(rejected.status, 0);
    assert.match(rejected.stderr, /differs from approved digest/);
    assert.equal(readFileSync(join(output, 'before-staging.json'), 'utf8'), JSON.stringify(retained));
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
});

test('canonical repair publishes an unbuilt untested source-approved proposal using only an isolated index', () => {
  const root = mkdtempSync(join(tmpdir(), '.canonical-repair-'));
  const workspace = join(root, 'checkout');
  const artifacts = join(root, 'artifacts');
  const output = join(root, 'canonical');
  const previousIndex = process.env.GIT_INDEX_FILE;
  mkdirSync(workspace);
  mkdirSync(artifacts);
  mkdirSync(output);
  const path = 'tools/wta/src/routing.rs';
  const source = join(workspace, path);
  const tail = Array.from({ length: 99 }, (_, i) => `// stable line ${i + 2}\n`).join('');
  const git = (...args) => execFileSync('git', args, { cwd: workspace, encoding: 'utf8', timeout: 30_000 }).trim();
  try {
    git('init', '--quiet');
    git('config', 'user.name', 'Local canonical fixture');
    git('config', 'user.email', 'fixture@example.invalid');
    git('config', 'core.autocrlf', 'false');
    mkdirSync(join(workspace, 'tools', 'wta', 'src'), { recursive: true });
    writeFileSync(source, 'fn route() { /* bound */ }\n' + tail);
    git('add', '.');
    git('commit', '--quiet', '-m', 'Base');
    const base = git('rev-parse', 'HEAD');
    writeFileSync(source, 'fn route() { /* bypass */ }\n' + tail);
    git('add', '.');
    git('commit', '--quiet', '-m', 'Reviewed head');
    const head = git('rev-parse', 'HEAD');
    const inputs = buildScope(base, head, 17, 'same-repo', `M\0${path}\0`, base, 'repair');
    const current = buildScope(base, head, 17, 'same-repo', `M\0${path}\0`, base, 'repair', readImmutableHunks(inputs, workspace));
    writeFileSync(source, 'fn route() { /* bound repair */ }\n' + tail);
    const patch = execFileSync('git', ['diff', '--binary', '--full-index', 'HEAD'], { cwd: workspace, encoding: 'utf8' });
    const digest = createHash('sha256').update(patch).digest('hex');
    git('restore', '--', path);
    const candidate = {
      ...createReportTemplate(current), summary: 'Source-approved owner binding proposal.', summaryMarkdown: PROPOSAL_MD,
      checks: [
        { name: 'deterministic-scope', status: 'pass', headSha: head, evidence: 'Immutable scope.' },
      ],
      review: { status: 'source-pass', reviewer: 'security-repair-verifier', headSha: head, patchSha256: digest, evidence: 'Independent exact-patch source review. Tests have not run.' },
      findings: [{
        rule: 'session-route-target-binding', severity: 'high', confidence: 'high', category: 'session-routing',
        file: path, startLine: 1, endLine: 1, observed: 'Bypassed binding.', expected: 'Bound owner.', impact: 'Wrong-pane mutation.',
        evidence: [{ kind: 'source-trace', reference: `${path}:1`, detail: 'New bypass.' }],
        proposedFix: 'Restore binding.', validation: 'Original PR reviewer owns build/test validation.',
        fixDisposition: { state: 'proposed', reason: 'Independently source-reviewed; not built or tested.' },
      }], patch: [{ path, summary: 'Restore binding.' }],
    };
    const scopePath = join(artifacts, 'scope.json');
    writeFileSync(scopePath, JSON.stringify(current));
    writeFileSync(join(artifacts, 'security-findings.validated.json'), JSON.stringify(validateReport(candidate, current)));
    const detectorPath = join(artifacts, 'detector.json');
    writeFileSync(detectorPath, JSON.stringify(detectorProof(current, validateReport(candidate, current), patch)));
    writeFileSync(join(artifacts, 'security-repair.patch'), patch);
    const environment = {
      GITHUB_REPOSITORY: 'owner/repo', PR_NUMBER: '17', RUN_ID: '123', EXPECTED_HEAD_SHA: head,
      EXPECTED_BASE_SHA: base, SAME_REPO: 'true', HEAD_REF: 'reviewed', DISPATCH_ID: 'fixed',
      EXPECTED_WORKFLOW_SHA: base,
      GITHUB_OUTPUT: join(root, 'outputs'),
    };
    const run = { id: 123, repository: { full_name: 'owner/repo' }, head_sha: base, run_attempt: 1,
      path: '.github/workflows/ghaw-pr-security.lock.yml', event: 'workflow_dispatch',
      display_title: 'Security Repair fixed', status: 'completed', conclusion: 'success' };
    const jobs = publicationJobs(true);
    const request = endpoint => {
      if (endpoint === 'pulls/17') return { base: { sha: base }, head: { sha: head, ref: 'reviewed', repo: { full_name: 'owner/repo' } } };
      if (endpoint === 'actions/runs/123') return run;
      if (endpoint === 'actions/runs/123/attempts/1/jobs?per_page=100&page=1') return { jobs };
      if (endpoint === 'actions/runs/123/artifacts?per_page=100&page=1') return { artifacts: [
        detectorArtifact(base),
      ] };
      throw new Error('Unexpected endpoint');
    };
    process.env.GIT_INDEX_FILE = join(root, 'isolated.index');
    const paths = name => ({
      '--scope': scopePath, '--artifacts': artifacts, '--output': output, '--detector-proof': detectorPath,
    })[name];
    git('read-tree', head);
    const initialIndex = git('write-tree');
    for (const extra of [
      { detectionSuccess: false }, { detectionConclusion: 'warning' }, { runId: '124' },
      { runAttempt: 2 }, { patchSha256: '0'.repeat(64) }, { reportSha256: '0'.repeat(64) },
    ]) {
      writeFileSync(detectorPath, JSON.stringify({ ...detectorProof(current, validateReport(candidate, current), patch), ...extra }));
      assert.throws(() => preparePublication({ environment, request, workspace, paths }), /attestation/);
      assert.equal(git('write-tree'), initialIndex, 'untrusted detector outcome cannot mutate the repair index');
      assert.throws(() => readFileSync(environment.GITHUB_OUTPUT));
      assert.throws(() => readFileSync(join(output, 'security-repair.patch')));
    }
    writeFileSync(detectorPath, JSON.stringify(detectorProof(current, validateReport(candidate, current), patch)));
    preparePublication({ environment, request, workspace, paths: name => ({
      '--scope': scopePath, '--artifacts': artifacts, '--output': output, '--detector-proof': detectorPath,
    })[name] });
    assert.equal(readFileSync(source, 'utf8'), 'fn route() { /* bypass */ }\n' + tail);
    assert.equal(git('show', `:${path}`), ('fn route() { /* bound repair */ }\n' + tail).trim());
    assert.equal(readFileSync(join(output, 'security-repair.patch'), 'utf8'), patch);
    assert.match(readFileSync(environment.GITHUB_OUTPUT, 'utf8'), /^publication=push\n/);
    assert.equal(readFileSync(join(output, 'security-status.txt'), 'utf8'), 'pass\n');
    const publishedReport = validateReport(candidate, current);
    assert.deepEqual(JSON.parse(readFileSync(join(output, 'security-scope.json'), 'utf8')), current);
    assert.deepEqual(JSON.parse(readFileSync(join(output, 'security-findings.json'), 'utf8')), publishedReport);
    assert.equal(publishedReport.findings[0].fixDisposition.state, 'proposed');
    assert(!publishedReport.checks.some(check => check.name !== 'deterministic-scope' && check.status === 'pass'));
    assert.match(readFileSync(join(output, 'security-summary.md'), 'utf8'), /Proposed fixes are not built or tested by this workflow/);
    assert(!readFileSync(join(output, 'security-summary.md'), 'utf8').includes('Fixed and validated'));
    const authorizedIndex = git('write-tree');
    writeFileSync(source, 'fn route() { /* bound repair */ }\n' + tail.replace('stable line 100', 'unrelated rewrite'));
    const extraPatch = execFileSync('git', ['diff', '--binary', '--full-index', head], { cwd: workspace, encoding: 'utf8' });
    writeFileSync(source, 'fn route() { /* bypass */ }\n' + tail);
    const extraDigest = createHash('sha256').update(extraPatch).digest('hex');
    const extraReport = { ...candidate, review: { ...candidate.review, patchSha256: extraDigest } };
    writeFileSync(join(artifacts, 'security-findings.validated.json'), JSON.stringify(extraReport));
    writeFileSync(join(artifacts, 'security-repair.patch'), extraPatch);
    writeFileSync(detectorPath, JSON.stringify(detectorProof(current, extraReport, extraPatch)));
    assert.throws(() => preparePublication({ environment, request, workspace, paths: name => ({
      '--scope': scopePath, '--artifacts': artifacts, '--output': output, '--detector-proof': detectorPath,
    })[name] }), /actual repair changes/);
    assert.equal(git('write-tree'), authorizedIndex, 'digest-bound extra edits cannot enter the publication index');
  } finally {
    if (previousIndex === undefined) delete process.env.GIT_INDEX_FILE;
    else process.env.GIT_INDEX_FILE = previousIndex;
    rmSync(root, { recursive: true, force: true });
  }
});

function scope(relation = 'same-repo') {
  return buildScope(
    BASE,
    HEAD,
    17,
    relation,
    'M\0tools/wta/src/master/mod.rs\0M\0tools/wta/src/logging.rs\0M\0.github/workflows/build.yml\0',
  );
}

function repairScope() {
  return buildScope(
    BASE,
    HEAD,
    17,
    'same-repo',
    'M\0tools/wta/src/master/mod.rs\0M\0tools/wta/src/logging.rs\0',
    BASE,
    'repair',
    ['tools/wta/src/master/mod.rs', 'tools/wta/src/logging.rs'].map(path => ({
      ...REGULAR_TREE_MODES, path, headLineCount: 120, hunks: [{ baseStart: 20, baseCount: 5, headStart: 20, headCount: 5 }],
    })),
  );
}

function repairScopeWithStatus(status) {
  return buildScope(
    BASE,
    HEAD,
    17,
    'same-repo',
    `${status}\0tools/wta/src/master/mod.rs\0`,
    BASE,
    'repair',
    [{ ...REGULAR_TREE_MODES, path: 'tools/wta/src/master/mod.rs', headLineCount: 120,
      hunks: [{ baseStart: 20, baseCount: 5, headStart: 20, headCount: 5 }] }],
  );
}

function repairCandidate(current, path, line = 1) {
  return {
    ...createReportTemplate(current), summary: 'Localized production repair candidate.', summaryMarkdown: PROPOSAL_MD,
    review: { status: 'pending', reviewer: 'security-repair-verifier', evidence: 'Awaiting independent source review.' },
    findings: [{
      rule: 'session-route-target-binding', severity: 'high', confidence: 'high', category: 'session-routing',
      file: path, startLine: line, endLine: line,
      observed: 'Changed route bypasses owner binding.', expected: 'Preserve owner binding.', impact: 'Wrong-session mutation.',
      evidence: [{ kind: 'source-trace', reference: `${path}:${line}`, detail: 'Changed route source trace.' }],
      proposedFix: 'Restore owner lookup.', validation: 'Run focused wrong-session tests.',
      fixDisposition: { state: 'proposed', reason: 'Awaiting source review and trusted validation.' },
    }],
    patch: [{ path, summary: 'Restore owner lookup.' }],
  };
}

const TEST_REPAIR_PATHS = [
  'tools/wta/src/tests.rs', 'tools/wta/src/test.rs',
  'tools/wta/src/routing_tests.rs', 'tools/wta/src/routing_test.rs',
  'tools/wta/src/test_support.rs', 'tools/wta/src/tests/routing.rs',
  'tools/wta/src/test/routing.rs', 'tools/wta/src/test_support/routing.rs',
  'tools/wta/src/Tests/routing.rs',
];

test('test target guard applies to candidate, proposal, final and actual patch, not complete PR scope', () => {
  for (const path of TEST_REPAIR_PATHS) {
    const current = buildScope(BASE, HEAD, 17, 'same-repo', `M\0${path}\0`, BASE, 'repair', [{
      ...REGULAR_TREE_MODES, path, headLineCount: 1, hunks: [{ baseStart: 1, baseCount: 1, headStart: 1, headCount: 1 }],
    }]);
    assert.doesNotThrow(() => validateRepairScope(current));
    assert.throws(() => validateRepairTargetPath(path), /test-only repair target/);
    const patch = `diff --git a/${path} b/${path}\n--- a/${path}\n+++ b/${path}\n@@ -1 +1 @@\n-old\n+new\n`;
    const candidate = repairCandidate(current, path);
    assert.throws(() => validateCandidate(candidate, current), /test-only repair target/);
    const proposal = { ...candidate, review: {
      status: 'source-pass', reviewer: 'security-repair-verifier', headSha: HEAD,
      patchSha256: createHash('sha256').update(patch).digest('hex'), evidence: 'Independent source review fixture.',
    } };
    assert.throws(() => validateProposal(proposal, current), /test-only repair target/);
    assert.throws(() => validateReport(proposal, current), /test-only repair target/);
    assert.throws(() => validateRepairChanges(current, patch), /test-only repair target/);
    assert.throws(() => validatePatch(proposal, [path], patch, current), /test-only repair target/);
  }
});

test('native writes and staging reject test targets without changing bytes or index; mixed production repair remains eligible', () => {
  const root = mkdtempSync(join(tmpdir(), '.test-target-policy-'));
  const workspace = join(root, 'source');
  const target = join(root, 'target');
  mkdirSync(workspace);
  const git = (...args) => execFileSync('git', args, { cwd: workspace, encoding: 'utf8', timeout: 30_000 }).trim();
  const production = 'tools/wta/src/master/routing.rs';
  const paths = [production, ...TEST_REPAIR_PATHS.filter(path => !path.includes('/Tests/'))];
  const source = 'fn route() { /* base */ }\n#[cfg(test)]\nmod tests { #[test] fn unrelated() {} }\n';
  try {
    git('init', '--quiet');
    git('config', 'user.name', 'Local contract fixture');
    git('config', 'user.email', 'fixture@example.invalid');
    git('config', 'core.autocrlf', 'false');
    for (const path of paths) {
      const destination = join(workspace, ...path.split('/'));
      mkdirSync(join(destination, '..'), { recursive: true });
      writeFileSync(destination, source);
    }
    git('add', '.');
    git('commit', '--quiet', '-m', 'Fixture base');
    const base = git('rev-parse', 'HEAD');
    for (const path of paths) writeFileSync(join(workspace, ...path.split('/')), source.replace('base', 'changed'));
    git('add', '.');
    git('commit', '--quiet', '-m', 'Fixture head');
    const head = git('rev-parse', 'HEAD');
    git('-c', 'core.autocrlf=false', 'clone', '--quiet', '--no-hardlinks', workspace, target);
    const raw = paths.map(path => `M\0${path}\0`).join('');
    const inputs = buildScope(base, head, 17, 'same-repo', raw, base, 'repair');
    const current = buildScope(base, head, 17, 'same-repo', raw, base, 'repair', readImmutableHunks(inputs, workspace));
    assert.doesNotThrow(() => validateRepairScope(current));
    const indexBefore = readFileSync(join(workspace, '.git', 'index'));
    const targetIndexBefore = readFileSync(join(target, '.git', 'index'));
    for (const path of paths.slice(1)) {
      const destination = join(workspace, ...path.split('/'));
      const before = readFileSync(destination);
      assert.throws(() => writeSecurityRepair(current, workspace, path, 'repaired\n'), /test-only repair target/);
      assert.throws(() => replaceSecurityRepairText(current, workspace, path,
        JSON.stringify([{ oldText: 'changed', newText: 'repaired' }])), /test-only repair target/);
      assert.throws(() => stageRepairFiles(repairCandidate(current, path), workspace, target), /test-only repair target/);
      assert.deepEqual(readFileSync(destination), before);
      assert.deepEqual(readFileSync(join(target, ...path.split('/'))), before);
    }
    assert.deepEqual(readFileSync(join(workspace, '.git', 'index')), indexBefore);
    assert.deepEqual(readFileSync(join(target, '.git', 'index')), targetIndexBefore);
    const candidate = repairCandidate(current, production);
    assert.doesNotThrow(() => validateCandidate(candidate, current));
    const repaired = source.replace('base', 'owner bound');
    const result = writeSecurityRepair(current, workspace, production, repaired);
    const proposal = { ...candidate, review: {
      status: 'source-pass', reviewer: 'security-repair-verifier', headSha: head,
      patchSha256: result.patchSha256, evidence: 'Fixture approval; semantic ownership is not mechanically classified.',
    } };
    assert.doesNotThrow(() => validateProposal(proposal, current));
    assert.doesNotThrow(() => validateReport(proposal, current));
    validatePatch(proposal, [production], result.patch, current);
    assert.deepEqual(stageRepairFiles(proposal, workspace, target), [production]);
    assert.equal(readFileSync(join(target, ...production.split('/')), 'utf8'), repaired);
    for (const path of paths.slice(1)) {
      assert.equal(readFileSync(join(workspace, ...path.split('/')), 'utf8'), source.replace('base', 'changed'));
      assert.equal(readFileSync(join(target, ...path.split('/')), 'utf8'), source.replace('base', 'changed'));
    }
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
});

function report(overrides = {}, relation = 'same-repo') {
  const current = scope(relation);
  return {
    version: 1,
    prNumber: 17,
    baseSha: BASE,
    headSha: HEAD,
    scopeSha256: current.scopeSha256,
    repositoryRelation: relation,
    mode: 'guide',
    summary: 'No security regression found.',
    summaryMarkdown: SUMMARY_MD,
    checks: [
      { name: 'deterministic-scope', status: 'pass', headSha: HEAD, evidence: 'Immutable diff classified.' },
      { name: 'native-windows', status: 'skipped', evidence: 'Not available in Linux.' },
    ],
    review: { status: 'not-required', reviewer: 'none', evidence: 'No automatic repair was attempted.' },
    findings: [],
    patch: [],
    ...overrides,
  };
}

test('unrelated unchanged line cannot authorize an automatic repair', () => {
  const current = buildScope(BASE, HEAD, 17, 'same-repo', 'M\0tools/wta/src/master/mod.rs\0',
    BASE, 'repair', [{
      ...REGULAR_TREE_MODES, path: 'tools/wta/src/master/mod.rs', headLineCount: 120,
      hunks: [{ baseStart: 10, baseCount: 1, headStart: 10, headCount: 1 }],
    }]);
  const candidate = {
    ...createReportTemplate(current), summary: 'Repair candidate.', summaryMarkdown: PROPOSAL_MD,
    review: { status: 'pending', reviewer: 'security-repair-verifier', evidence: 'Awaiting independent review.' },
    findings: [{
      rule: 'session-route-target-binding', severity: 'high', confidence: 'high', category: 'session-routing',
      file: 'tools/wta/src/master/mod.rs', startLine: 100, endLine: 100,
      observed: 'Unchanged pre-existing route.', expected: 'Owner binding.', impact: 'Wrong session.',
      evidence: [{ kind: 'source-trace', reference: 'tools/wta/src/master/mod.rs:100', detail: 'Pre-existing route.' }],
      proposedFix: 'Restore binding.', validation: 'Run focused tests.',
      fixDisposition: { state: 'proposed', reason: 'Awaiting validation.' },
    }],
    patch: [{ path: 'tools/wta/src/master/mod.rs', summary: 'Restore binding.' }],
  };
  assert.throws(() => validateCandidate(candidate, current), /immutable HEAD diff hunk/);
  const proposal = structuredClone(candidate);
  proposal.review = {
    status: 'source-pass', reviewer: 'security-repair-verifier', headSha: HEAD,
    patchSha256: PATCH_SHA256, evidence: 'Independent exact-patch review.',
  };
  assert.throws(() => validateProposal(proposal, current), /immutable HEAD diff hunk/);
  const final = structuredClone(proposal);
  assert.throws(() => validateReport(final, current), /immutable HEAD diff hunk/);
  for (const [input, validate] of [[candidate, validateCandidate], [proposal, validateProposal], [final, validateReport]]) {
    input.findings[0].startLine = 10;
    input.findings[0].endLine = 10;
    assert.doesNotThrow(() => validate(input, current));
    input.findings[0].endLine = 121;
    assert.throws(() => validate(input, current), /source EOF/);
    input.findings[0].endLine = 10;
  }
  const tampered = structuredClone(current);
  tampered.immutableHunks[0].hunks[0].headStart = 100;
  assert.throws(() => validateCandidate(candidate, tampered), /scope identity/);
  const legacy = buildScope(BASE, HEAD, 17, 'same-repo', 'M\0tools/wta/src/master/mod.rs\0', BASE, 'repair');
  assert.throws(() => validateCandidate({ ...candidate, scopeSha256: legacy.scopeSha256 }, legacy), /immutable regular 100644/);
  const blocked = structuredClone(candidate);
  blocked.findings[0].startLine = blocked.findings[0].endLine = 100;
  blocked.findings[0].fixDisposition.state = 'blocked';
  blocked.review = { status: 'not-required', reviewer: 'none', evidence: 'Guidance only.' };
  blocked.patch = [];
  assert.doesNotThrow(() => validateCandidate(blocked, current));
  const root = mkdtempSync(join(tmpdir(), '.hunk-submission-'));
  try {
    const path = join(root, 'report.json');
    writeFileSync(path, 'original');
    const unrelated = structuredClone(candidate);
    unrelated.findings[0].startLine = unrelated.findings[0].endLine = 100;
    assert.throws(() => submitSecurityReport(JSON.stringify(unrelated), current, path), /immutable HEAD diff hunk/);
    assert.equal(readFileSync(path, 'utf8'), 'original');
    assert.equal(submitSecurityReport(JSON.stringify(candidate), current, path).accepted, true);
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
});

test('actual segments use immutable HEAD coordinates rather than hunk overlap or candidate offsets', () => {
  const path = 'tools/wta/src/master/mod.rs';
  const current = buildScope(BASE, HEAD, 17, 'same-repo', `M\0${path}\0`, BASE, 'repair', [{
    ...REGULAR_TREE_MODES, path, headLineCount: 120, hunks: [
      { baseStart: 10, baseCount: 1, headStart: 10, headCount: 1 },
      { baseStart: 20, baseCount: 2, headStart: 20, headCount: 0 },
      { baseStart: 32, baseCount: 3, headStart: 30, headCount: 3 },
      { baseStart: 122, baseCount: 1, headStart: 120, headCount: 1 },
    ],
  }]);
  const patch = text => `diff --git a/${path} b/${path}\n--- a/${path}\n+++ b/${path}\n${text}`;
  for (const text of [
    '@@ -10 +10 @@\n-old\n+fixed\n',
    '@@ -9,0 +10,2 @@\n+insert\n+insert2\n',
    '@@ -10,0 +11 @@\n+insert\n',
    '@@ -10 +9,0 @@\n-removed\n',
    '@@ -20 +20 @@\n-surviving deletion context\n+restore\n',
    '@@ -19,0 +20 @@\n+restore removed original line\n',
    '@@ -10,0 +11,3 @@\n+a\n+b\n+c\n@@ -30 +33 @@\n-old\n+fixed\n',
    '@@ -30,3 +30,0 @@\n-a\n-b\n-c\n@@ -120 +117 @@\n-last\n+fixed last\n',
    '@@ -120,0 +121 @@\n+new EOF\n',
  ]) assert.doesNotThrow(() => validateRepairChanges(current, patch(text)), text);
  for (const text of [
    '@@ -10 +10 @@\n-old\n+fixed\n@@ -100 +100 @@\n-unrelated\n+changed\n',
    '@@ -9,2 +9,2 @@\n-unchanged context\n-changed line\n+rewritten context\n+fixed\n',
    '@@ -10,91 +10 @@\n' + Array.from({ length: 91 }, () => '-old\n').join('') + '+replacement\n',
    '@@ -8,0 +9 @@\n+before unrelated line\n',
    '@@ -11,0 +12 @@\n+after unrelated line\n',
    '@@ -10,0 +11,3 @@\n+a\n+b\n+c\n@@ -33 +36 @@\n-outside despite candidate offsets\n+fixed\n',
    '@@ -119 +119 @@\n-unchanged before EOF\n+fixed\n',
    '@@ -121,0 +122 @@\n+past EOF\n',
  ]) assert.throws(() => validateRepairChanges(current, patch(text)), /actual repair changes|EOF/, text);
  const contextPatch = patch('@@ -9,3 +9,3 @@\n unchanged\n-old\n+fixed\n unchanged\n');
  assert.doesNotThrow(() => validateRepairChanges(current, contextPatch));
  assert.throws(() => validateRepairChanges(current, contextPatch.replace(' unchanged\n', '-unchanged\n+rewritten\n')),
    /actual repair changes/);
  const tampered = structuredClone(current);
  tampered.immutableHunks[0].hunks[0].headCount = 100;
  assert.throws(() => validateRepairChanges(tampered, contextPatch), /scope identity/);
});

test('empty C++ and mixed-scope guidance is valid while actual C++ repairs remain forbidden', () => {
  const cpp = 'src/cascadia/TerminalApp/TerminalPage.cpp';
  const rust = 'tools/wta/src/master/mod.rs';
  const patch = `diff --git a/${cpp} b/${cpp}\n--- a/${cpp}\n+++ b/${cpp}\n@@ -1 +1 @@\n-old\n+proposed\n`;
  for (const paths of [[cpp], [cpp, rust]]) {
    const current = buildScope(BASE, HEAD, 17, 'same-repo', paths.map(path => `M\0${path}\0`).join(''),
      BASE, 'repair', paths.map(path => ({
        ...REGULAR_TREE_MODES, path, headLineCount: 1,
        hunks: [{ baseStart: 1, baseCount: 1, headStart: 1, headCount: 1 }],
      })));
    assert.doesNotThrow(() => validateRepairChanges(current, ''), 'no repair must not require Rust-only eligibility');
    assert.throws(() => validateRepairChanges(current, patch), /non-WTA-source paths/);
    const tampered = structuredClone(current);
    tampered.immutableHunks[0].headLineCount = 2;
    assert.throws(() => validateRepairChanges(tampered, ''), /scope identity/, 'empty patches still require immutable authority');
  }
});

test('nonempty patch API requires explicit immutable authority even with a matching digest', () => {
  const path = 'tools/wta/src/master/mod.rs';
  const current = buildScope(BASE, HEAD, 17, 'same-repo', `M\0${path}\0`, BASE, 'repair', [{
    ...REGULAR_TREE_MODES, path, headLineCount: 1000, hunks: [{ baseStart: 10, baseCount: 1, headStart: 10, headCount: 1 }],
  }]);
  const valid = `diff --git a/${path} b/${path}\n--- a/${path}\n+++ b/${path}\n@@ -10 +10 @@\n-old\n+fixed\n`;
  const extra = valid + '@@ -1000 +1000 @@\n-unchanged\n+unrelated\n';
  const report = {
    ...createReportTemplate(current), patch: [{ path }],
    review: { patchSha256: createHash('sha256').update(extra).digest('hex') },
  };
  assert.throws(() => validatePatch(report, [path], extra), /authoritative immutable scope/);
  assert.throws(() => validatePatch(report, [path], extra, current), /actual repair changes/);
  for (const invalid of [null, {}, [], { ...current, immutableHunks: undefined }]) {
    assert.throws(() => validatePatch(report, [path], extra, invalid), /scope|identity/);
  }
  const bounded = { ...report, review: { patchSha256: createHash('sha256').update(valid).digest('hex') } };
  assert.doesNotThrow(() => validatePatch(bounded, [path], valid, current));
  assert.throws(() => validatePatch(bounded, [path], valid), /authoritative immutable scope/);
  assert.throws(() => validatePatch({ ...bounded, headSha: BASE }, [path], valid, current), /report identity/);
  assert.throws(() => validatePatch(bounded, [path], '', current), /nonempty actual patch/);
  const headerOnly = `diff --git a/${path} b/${path}\n`;
  assert.throws(() => validatePatch(bounded, [path], headerOnly, current), /actual change hunks/);
  assert.throws(() => validatePatch({ patch: [] }, [], valid), /authoritative immutable scope/);
  assert.doesNotThrow(() => validatePatch({ patch: [] }, [], ''));
});

test('native writer rejects same-file extra edits and formatter rewrites before touching bytes or index', () => {
  const root = mkdtempSync(join(tmpdir(), '.actual-repair-bounds-'));
  const path = 'tools/wta/src/master/mod.rs';
  const other = 'tools/wta/src/logging.rs';
  const source = join(root, path);
  const git = (...args) => execFileSync('git', args, { cwd: root, encoding: 'utf8', timeout: 30_000 }).trim();
  try {
    git('init', '--quiet');
    git('config', 'core.autocrlf', 'false');
    git('config', 'user.name', 'Fixture');
    git('config', 'user.email', 'fixture@example.invalid');
    mkdirSync(join(root, 'tools', 'wta', 'src', 'master'), { recursive: true });
    const lines = Array.from({ length: 1000 }, (_, i) => `original line ${i + 1}\n`);
    lines[440] = 'let owner = owners.get(&secret);\n';
    writeFileSync(source, lines.join(''));
    writeFileSync(join(root, other), 'original\n');
    git('add', '.');
    git('commit', '--quiet', '-m', 'Base');
    const base = git('rev-parse', 'HEAD');
    lines[440] = 'let owner = owners.values().next();\n';
    writeFileSync(source, lines.join(''));
    writeFileSync(join(root, other), 'changed\n');
    git('add', '.');
    git('commit', '--quiet', '-m', 'Head');
    const head = git('rev-parse', 'HEAD');
    const raw = `M\0${path}\0M\0${other}\0`;
    const inputs = buildScope(base, head, 17, 'same-repo', raw, base, 'repair');
    const current = buildScope(base, head, 17, 'same-repo', raw, base, 'repair', readImmutableHunks(inputs, root));
    const original = readFileSync(source);
    const index = git('write-tree');
    const valid = original.toString().replace('.values().next()', '.get(&secret)');
    for (const content of [
      valid.replace('original line 1000', 'unrelated edited line 1000'),
      valid.replaceAll('original line', 'formatter rewrote original line'),
    ]) {
      assert.throws(() => writeSecurityRepair(current, root, path, content), /actual repair changes/);
      assert.deepEqual(readFileSync(source), original);
      assert.equal(git('write-tree'), index);
    }
    assert.throws(() => replaceSecurityRepairText(current, root, path, JSON.stringify([
      { oldText: '.values().next()', newText: '.get(&secret)' },
      { oldText: 'original line 1000', newText: 'extra change' },
    ])), /actual repair changes/);
    assert.deepEqual(readFileSync(source), original);
    const validInspection = writeSecurityRepair(current, root, path, valid);
    assert.match(validInspection.patch, /\.get\(&secret\)/);
    assert.equal(git('write-tree'), index);
    writeFileSync(join(root, other), 'bounded second file repair\n');
    assert.doesNotThrow(() => inspectSecurityRepair(current, root));
    writeFileSync(source, valid.replace('original line 1000', 'unrelated extra'));
    assert.throws(() => inspectSecurityRepair(current, root), /actual repair changes/);
    const report = { patch: [{ path }, { path: other }], review: { patchSha256: createHash('sha256').update(
      execFileSync('git', ['diff', '--binary', head], { cwd: root, encoding: 'utf8' })).digest('hex') } };
    assert.throws(() => validatePatch(report, [path, other],
      execFileSync('git', ['diff', '--binary', head], { cwd: root, encoding: 'utf8' }), current), /actual repair changes/);
    const target = join(root, 'staging-target');
    git('-c', 'core.autocrlf=false', 'clone', '--quiet', '--no-hardlinks', root, target);
    const stageReport = {
      ...createReportTemplate(current), patch: [{ path: other }, { path }],
      findings: [
        { file: other, startLine: 1, endLine: 1, fixDisposition: { state: 'proposed' } },
        { file: path, startLine: 441, endLine: 441, fixDisposition: { state: 'proposed' } },
      ],
    };
    assert.throws(() => stageRepairFiles(stageReport, root, target), /actual repair changes/);
    assert.equal(readFileSync(join(target, other), 'utf8'), 'changed\n',
      'no earlier valid path may be copied before every candidate path passes');
    assert.deepEqual(readFileSync(join(target, path)), original);
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
});

test('trusted Git scope binds exact changes, deletion mapping, renames, modes and empty HEAD', () => {
  const root = mkdtempSync(join(tmpdir(), '.immutable-hunks-'));
  const path = 'tools/wta/src/routing.rs';
  const validator = fileURLToPath(new URL('./security-review.mjs', import.meta.url));
  const git = (...args) => execFileSync('git', args, { cwd: root, encoding: 'utf8', timeout: 30_000 }).trim();
  const source = join(root, path);
  const lines = Array.from({ length: 120 }, (_, index) => `line ${index + 1}\n`);
  try {
    git('init', '--quiet');
    git('config', 'user.name', 'Local contract fixture');
    git('config', 'user.email', 'fixture@example.invalid');
    git('config', 'core.autocrlf', 'false');
    mkdirSync(join(root, 'tools', 'wta', 'src'), { recursive: true });
    writeFileSync(source, lines.join(''));
    git('add', '.');
    git('commit', '--quiet', '-m', 'Fixture base');
    const base = git('rev-parse', 'HEAD');
    const changed = [...lines];
    changed[9] = 'changed line 10\n';
    writeFileSync(source, changed.join(''));
    git('add', '.');
    git('commit', '--quiet', '-m', 'Fixture head');
    const head = git('rev-parse', 'HEAD');
    const scopePath = join(root, 'scope.json');
    const cli = spawnSync(process.execPath, [validator, 'scope', '--base', base, '--head', head,
      '--pr', '17', '--relation', 'same-repo', '--mode', 'repair', '--output', scopePath],
    { cwd: root, encoding: 'utf8', timeout: 30_000 });
    assert.equal(cli.status, 0, cli.stderr);
    const current = JSON.parse(readFileSync(scopePath, 'utf8'));
    assert.deepEqual(current.immutableHunks, [{
      ...REGULAR_TREE_MODES, path, headLineCount: 120, hunks: [{ baseStart: 10, baseCount: 1, headStart: 10, headCount: 1 }],
    }]);
    const candidate = {
      ...createReportTemplate(current), summary: 'A localized repair candidate.',
      review: { status: 'pending', reviewer: 'security-repair-verifier', evidence: 'Awaiting source review.' },
      findings: [{
        rule: 'session-route-target-binding', severity: 'high', confidence: 'high', category: 'session-routing',
        file: path, startLine: 100, endLine: 100, observed: 'Route.', expected: 'Owner binding.', impact: 'Wrong session.',
        evidence: [{ kind: 'source-trace', reference: `${path}:100`, detail: 'Route trace.' }],
        proposedFix: 'Bind owner.', validation: 'Focused tests.',
        fixDisposition: { state: 'proposed', reason: 'Awaiting trusted validation.' },
      }], patch: [{ path, summary: 'Bind owner.' }],
    };
    assert.throws(() => validateCandidate(candidate, current), /immutable HEAD diff hunk/);
    const proposal = structuredClone(candidate);
    proposal.review = {
      status: 'source-pass', reviewer: 'security-repair-verifier', headSha: head,
      patchSha256: PATCH_SHA256, evidence: 'Independent exact-patch source review.',
    };
    assert.throws(() => validateProposal(proposal, current), /immutable HEAD diff hunk/);
    assert.throws(() => validateReport(proposal, current), /immutable HEAD diff hunk/);
    const reportPath = join(root, 'report.json');
    writeFileSync(reportPath, JSON.stringify(proposal));
    const rejected = spawnSync(process.execPath, [validator, 'check-report', '--scope', scopePath, '--report', reportPath],
      { cwd: root, encoding: 'utf8', timeout: 30_000 });
    assert.equal(rejected.status, 1);
    assert.match(rejected.stderr, /immutable HEAD diff hunk/);
    unlinkSync(reportPath);
    const target = join(root, 'target');
    git('-c', 'core.autocrlf=false', 'clone', '--quiet', '--no-hardlinks', root, target);
    writeFileSync(source, changed.join('').replace('line 100\n', 'unrelated repaired line\n'));
    const regeneratedPath = join(root, 'regenerated-scope.json');
    const regenerated = spawnSync(process.execPath, [validator, 'scope', '--base', base, '--head', head,
      '--pr', '17', '--relation', 'same-repo', '--mode', 'repair', '--output', regeneratedPath],
    { cwd: root, encoding: 'utf8', timeout: 30_000 });
    assert.equal(regenerated.status, 0, regenerated.stderr);
    assert.deepEqual(JSON.parse(readFileSync(regeneratedPath, 'utf8')), current,
      'scope identity must remain identical after candidate workspace edits');
    unlinkSync(regeneratedPath);
    assert.throws(() => stageRepairFiles(candidate, root, target), /immutable HEAD diff hunk/);
    assert.equal(readFileSync(join(target, path), 'utf8'), changed.join(''));
    candidate.findings[0].startLine = candidate.findings[0].endLine = 10;
    proposal.findings[0].startLine = proposal.findings[0].endLine = 10;
    assert.doesNotThrow(() => validateCandidate(candidate, current));
    assert.doesNotThrow(() => validateProposal(proposal, current));
    assert.doesNotThrow(() => validateReport(proposal, current));
    assert.throws(() => stageRepairFiles(candidate, root, target), /actual repair changes/);
    assert.equal(readFileSync(join(target, path), 'utf8'), changed.join(''));
    writeFileSync(source, changed.join('').replace('changed line 10\n', 'bounded repaired change\n'));
    assert.deepEqual(stageRepairFiles(candidate, root, target), [path]);
    assert.equal(readFileSync(join(target, path), 'utf8'), readFileSync(source, 'utf8'));
    rmSync(target, { recursive: true, force: true });
    unlinkSync(scopePath);
    writeFileSync(source, `inserted first\ninserted second\n${changed.join('')}`);
    git('add', '.');
    const shiftedTree = git('write-tree');
    assert.deepEqual(readImmutableHunks(buildScope(base, shiftedTree, 17, 'same-repo', `M\0${path}\0`), root)[0].hunks, [
      { baseStart: 1, baseCount: 0, headStart: 1, headCount: 2 },
      { baseStart: 10, baseCount: 1, headStart: 12, headCount: 1 },
    ]);
    for (const [content, expected] of [
      [lines.filter((_, index) => index !== 9).join(''), { baseStart: 10, baseCount: 1, headStart: 10, headCount: 0 }],
      [lines.slice(0, -1).join(''), { baseStart: 120, baseCount: 1, headStart: 120, headCount: 0 }],
      [lines.slice(1).join(''), { baseStart: 1, baseCount: 1, headStart: 1, headCount: 0 }],
      ['', { baseStart: 1, baseCount: 120, headStart: 1, headCount: 0 }],
    ]) {
      writeFileSync(source, content);
      git('add', '.');
      const tree = git('write-tree');
      const inputs = buildScope(base, tree, 17, 'same-repo', `M\0${path}\0`, base, 'repair');
      const metadata = readImmutableHunks(inputs, root);
      assert.deepEqual(metadata[0].hunks, [expected]);
      const deletion = buildScope(base, tree, 17, 'same-repo', `M\0${path}\0`, base, 'repair', metadata);
      const anchor = Math.min(expected.headStart, metadata[0].headLineCount) || 1;
      const report = structuredClone(candidate);
      Object.assign(report, createReportTemplate(deletion), {
        summary: candidate.summary, findings: structuredClone(candidate.findings), patch: candidate.patch, review: candidate.review,
      });
      report.findings[0].startLine = report.findings[0].endLine = anchor;
      if (content) assert.doesNotThrow(() => validateCandidate(report, deletion));
      else assert.throws(() => validateCandidate(report, deletion), /source EOF/);
    }
    writeFileSync(source, lines.join(''));
    git('add', '.');
    git('update-index', '--chmod=+x', path);
    const modeTree = git('write-tree');
    const modeGuide = buildScope(base, modeTree, 17, 'fork', `M\0${path}\0`);
    assert.deepEqual(readImmutableHunks(modeGuide, root)[0].hunks, []);
    const modeReport = { ...createReportTemplate(modeGuide), summary: 'Mode-only guidance.',
      findings: [{ ...candidate.findings[0], startLine: 100, endLine: 100,
        fixDisposition: { state: 'blocked', reason: 'Mode change needs guidance, not automatic source repair.' } }] };
    assert.doesNotThrow(() => validateReport(modeReport, modeGuide));
    git('update-index', '--chmod=-x', path);
    const renamed = 'tools/wta/src/renamed.rs';
    git('mv', path, renamed);
    const renameTree = git('write-tree');
    const guide = buildScope(base, renameTree, 17, 'fork', `R100\0${path}\0${renamed}\0`);
    assert.deepEqual(readImmutableHunks(guide, root)[0].hunks, []);
    const guidance = { ...createReportTemplate(guide), summary: 'Rename guidance.',
      findings: [{ ...candidate.findings[0], file: path, startLine: 100, endLine: 100,
        fixDisposition: { state: 'blocked', reason: 'Read-only unchanged context trace.' } }] };
    assert.doesNotThrow(() => validateReport(guidance, guide));
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
});

test('classifies project trust boundaries', () => {
  assert.deepEqual(classifyPath('tools/wta/src/master/mod.rs'), ['build-tooling', 'session-routing', 'wta', 'wta-rust']);
  assert(classifyPath('src/cascadia/TerminalProtocol/TerminalProtocol.idl').includes('com-protocol'));
  assert(classifyPath('src/cascadia/TerminalSettingsEditor/Settings.xaml').includes('product-source'));
  assert(classifyPath('src/cascadia/TerminalApp/TerminalApp.vcxproj').includes('product-source'));
  assert(classifyPath('test/e2e/tests/Feature.Agent.Tests.ps1').includes('product-tests'));
  assert(classifyPath('tools/wta/prompts/terminal-agent.md').includes('wta'));
  assert(classifyPath('.github/workflows/review.yml').includes('workflow-credentials'));
  assert(classifyPath('.github/skills/reviewer/SKILL.md').includes('workflow-credentials'));
  assert(classifyPath('.github/policies/resourceManagement.yml').includes('workflow-credentials'));
  assert(classifyPath('.github/instructions/security.instructions.md').includes('workflow-credentials'));
  assert(classifyPath('tools/razzle.cmd').includes('build-tooling'));
  assert(classifyPath('.cargo/config.toml').includes('build-tooling'));
});

test('Cargo configuration triggers review but cannot enter automatic repair', () => {
  const controller = readFileSync(new URL('../../../workflows/ghaw-pr-security-controller.yml', import.meta.url), 'utf8');
  assert(controller.includes('workflow_run:'));
  const cargoOnly = buildScope(BASE, HEAD, 17, 'same-repo', 'M\0.cargo/config.toml\0', BASE, 'repair');
  assert.equal(cargoOnly.applicable, true);
  assert(cargoOnly.domains.includes('build-tooling'));
  assert.throws(() => validateRepairScope(cargoOnly), /non-WTA-source paths/);
  const mixed = buildScope(BASE, HEAD, 17, 'same-repo',
    'M\0.cargo/config.toml\0M\0tools/wta/src/master/session_mcp.rs\0', BASE, 'repair');
  assert.equal(mixed.applicable, true);
  assert.throws(() => validateRepairScope(mixed), /non-WTA-source paths/);
});

test('installer scripts and bootstrap packaging have synchronized review coverage without automatic repair', () => {
  const controller = readFileSync(new URL('../../../workflows/ghaw-pr-security-controller.yml', import.meta.url), 'utf8');
  assert(controller.includes('workflow_run:'));
  for (const path of [
    'installer/Install-Msix.ps1', 'installer/install.cmd',
    'installer/install-local-terminal.ps1', 'installer/uninstall-local-terminal.ps1',
    'installer/bootstrap/src/main.rs', 'installer/bootstrap/Cargo.toml',
    'installer/bootstrap/Cargo.lock',
  ]) {
    const domains = classifyPath(path);
    assert(domains.includes('packaging-paths-diagnostics'));
    assert(domains.includes('build-tooling'));
    assert(!domains.includes('wta-rust'));
    if (/Cargo\.(?:toml|lock)$/.test(path)) assert(domains.includes('dependency-supply-chain'));
    const current = buildScope(BASE, HEAD, 17, 'same-repo', `M\0${path}\0`, BASE, 'repair');
    assert.equal(current.applicable, true);
    assert.throws(() => validateRepairScope(current), /non-WTA-source paths/);
    const mixed = buildScope(BASE, HEAD, 17, 'same-repo',
      `M\0${path}\0M\0tools/wta/src/master/session_mcp.rs\0`, BASE, 'repair');
    assert.throws(() => validateRepairScope(mixed), /non-WTA-source paths/);
  }
});

test('CI-completed controller preserves instruction classification without Rust repair eligibility', () => {
  const workflow = name => readFileSync(new URL(`../../../workflows/${name}`, import.meta.url), 'utf8');
  const controller = workflow('ghaw-pr-security-controller.yml');
  assert(controller.includes('workflow_run:'));
  assert(controller.includes("workflows: ['PR CI']"));
  assert(!controller.includes('  pull_request:'));
  for (const name of ['ghaw-pr-security.lock.yml']) {
    const worker = workflow(name);
    assert(worker.includes('GH_AW_AGENT_FILES: "AGENTS.md"'));
    assert(worker.includes('GH_AW_AGENT_FOLDERS: ".agents .github"'));
  }
  for (const path of [
    'AGENTS.md', '.agents/skills/reviewer/SKILL.md',
    '.github/instructions/security.instructions.md',
  ]) {
    assert.deepEqual(classifyPath(path), ['workflow-credentials']);
    const instructionOnly = buildScope(BASE, HEAD, 17, 'same-repo', `M\0${path}\0`, BASE, 'repair');
    assert.equal(instructionOnly.applicable, true);
    assert.throws(() => validateRepairScope(instructionOnly), /non-WTA-source paths/);
    const mixed = buildScope(BASE, HEAD, 17, 'same-repo',
      `M\0${path}\0M\0tools/wta/src/master/mod.rs\0`, BASE, 'repair');
    assert.equal(mixed.applicable, true);
    assert.throws(() => validateRepairScope(mixed), /non-WTA-source paths/);
  }
  for (const path of ['AGENTS.md.bak', 'docs/AGENTS.md', '.agents-backup/skills/reviewer/SKILL.md']) {
    assert.deepEqual(classifyPath(path), []);
  }
});

test('repair uses trusted fixed reviewer orchestration', () => {
  const workflow = name => readFileSync(new URL(`../../../workflows/${name}`, import.meta.url), 'utf8');
  const repair = workflow('ghaw-pr-security.md');
  assert(repair.includes('security-review-native/security-review-driver.mjs'));
  assert(repair.includes('watchdog-timeout: 600'));
  assert(repair.includes('max-retries: 0'));
  assert(repair.includes('install_copilot_cli.sh" 1.0.90'));
  assert(repair.includes('git show "$TRUSTED_SHA:.github/scripts/ghaw-pr-security/security-review-driver.mjs"'));
  assert(!repair.includes('## agent:'));
  const profile = readFileSync(new URL('../../../agents/security.agent.md', import.meta.url), 'utf8');
  const header = profile.split('---')[1];
  assert.match(header, /^tools:\r?\n  - read\r?\n  - skill\r?\n$/m);
  assert.doesNotMatch(header, /mcpscripts\/|safeoutputs\//);
  assert(repair.includes('--only hosted-profile'));
});

test('credential postcondition rejects retained helpers and headers rather than trusting cleanup exit', () => {
  const root = mkdtempSync(join(tmpdir(), 'ghaw-credential-postcondition-'));
  const previousGlobal = process.env.GIT_CONFIG_GLOBAL;
  const previousSystem = process.env.GIT_CONFIG_NOSYSTEM;
  const git = (...args) => execFileSync('git', args, { cwd: root, encoding: 'utf8', timeout: 30_000 });
  try {
    process.env.GIT_CONFIG_GLOBAL = join(root, 'isolated.gitconfig');
    process.env.GIT_CONFIG_NOSYSTEM = '1';
    writeFileSync(process.env.GIT_CONFIG_GLOBAL, '');
    git('init', '--quiet');
    assert.equal(verifyCredentialFree(root), true);
    git('config', 'credential.helper', 'retained-test-helper');
    assert.throws(() => verifyCredentialFree(root), /remains after cleanup/);
    git('config', '--unset-all', 'credential.helper');
    git('config', 'http.https://github.com/.extraheader', 'synthetic-test-header');
    assert.throws(() => verifyCredentialFree(root), /remains after cleanup/);
    git('config', '--unset-all', 'http.https://github.com/.extraheader');
    assert.equal(verifyCredentialFree(root), true);
  } finally {
    if (previousGlobal === undefined) delete process.env.GIT_CONFIG_GLOBAL;
    else process.env.GIT_CONFIG_GLOBAL = previousGlobal;
    if (previousSystem === undefined) delete process.env.GIT_CONFIG_NOSYSTEM;
    else process.env.GIT_CONFIG_NOSYSTEM = previousSystem;
    rmSync(root, { recursive: true, force: true });
  }
});

test('sensitive source paths remain applicable after rename or copy outside their domain', () => {
  for (const status of ['R100', 'C100']) {
    const current = buildScope(
      BASE, HEAD, 17, 'fork',
      `${status}\0.github/workflows/review.yml\0archive/review.txt\0`,
    );
    assert.equal(current.applicable, true);
    assert(current.domains.includes('workflow-credentials'));
    assert.equal(current.changedFiles[0].oldPath, '.github/workflows/review.yml');
    assert.equal(current.changedFiles[0].path, 'archive/review.txt');
  }
});

test('rejects unsafe changed paths', () => {
  for (const path of ['../escape.rs', '/tmp/file', 'C:/temp/file', 'a\\b.rs', 'a//b.rs']) {
    assert.throws(() => normalizePath(path));
  }
});

test('accepts no-findings and medium advice-only reports', () => {
  assert.equal(validateReport(report(), scope()).findings.length, 0);
  const candidate = report({
    findings: [{
      rule: 'diagnostic-metadata-overcollection',
      severity: 'medium',
      confidence: 'high',
      category: 'secret-handling',
      file: 'tools/wta/src/logging.rs',
      startLine: 10,
      endLine: 12,
      observed: 'The changed diagnostic records complete provider configuration.',
      expected: 'Log only non-sensitive identifiers.',
      impact: 'Diagnostics can expose sensitive configuration.',
      evidence: [{ kind: 'source-trace', reference: 'tools/wta/src/logging.rs:10-12', detail: 'The full structure reaches tracing.' }],
      proposedFix: 'Record a bounded identifier instead.',
      validation: 'Add a redaction test and run the focused WTA test.',
      fixDisposition: { state: 'advice-only', reason: 'Medium findings are not automatically fixed.' },
    }],
  });
  assert.match(validateReport(candidate, scope()).findings[0].id, /^ITSEC-[A-F0-9]{12}$/);
  const wrongDomain = structuredClone(candidate);
  wrongDomain.findings[0].category = 'cpp-memory';
  assert.throws(() => validateReport(wrongDomain, scope()), /invalid classification/);
  const wrongDisposition = structuredClone(candidate);
  wrongDisposition.findings[0].fixDisposition.state = 'blocked';
  assert.throws(() => validateReport(wrongDisposition, scope()), /invalid fix disposition/);
  assert.throws(() => validateReport({ ...candidate, summary: 's'.repeat(801) }, scope()), /at most 800/);
  assert.doesNotThrow(() => validateReport({ ...candidate, summary: 's'.repeat(800) }, scope()));
});

test('accepts wrong-session HIGH as blocking with a stable finding identity', () => {
  const candidate = report({
    findings: [{
      rule: 'session-route-target-binding',
      severity: 'high',
      confidence: 'high',
      category: 'session-routing',
      file: 'tools/wta/src/master/mod.rs',
      startLine: 20,
      endLine: 24,
      observed: 'Changed routing bypasses the authoritative session owner map.',
      expected: 'Resolve every request through session_to_helper.',
      impact: 'An action can reach the wrong pane.',
      evidence: [{ kind: 'source-trace', reference: 'tools/wta/src/master/mod.rs:20-24', detail: 'The new branch uses an unbound helper.' }],
      proposedFix: 'Restore the owner-bound lookup.',
      validation: 'Add a wrong-session test and run the WTA suite.',
      fixDisposition: { state: 'blocked', reason: 'No safe validated patch exists in the read-only workflow.' },
    }],
  });
  const validated = validateReport(candidate, scope());
  assert.equal(validated.findings[0].fixDisposition.state, 'blocked');
  assert.match(validated.findings[0].id, /^ITSEC-[A-F0-9]{12}$/);
});

test('independently source-reviewed HIGH proposals are final publishable reports without build or test claims', () => {
  const current = repairScope();
  const candidate = {
    ...report(),
    scopeSha256: current.scopeSha256,
    mode: 'repair',
    summaryMarkdown: PROPOSAL_MD,
    checks: [
      { name: 'deterministic-scope', status: 'pass', headSha: HEAD, evidence: 'Immutable diff classified.' },
    ],
    review: {
      status: 'source-pass',
      reviewer: 'security-repair-verifier',
      headSha: HEAD,
      patchSha256: PATCH_SHA256,
      evidence: 'Independent exact-patch source review returned SOURCE_PASS. Tests have not run.',
    },
    findings: [{
      rule: 'session-route-target-binding',
      severity: 'high',
      confidence: 'high',
      category: 'session-routing',
      file: 'tools/wta/src/master/mod.rs',
      startLine: 20,
      endLine: 24,
      observed: 'Changed routing bypasses owner binding.',
      expected: 'Preserve owner binding.',
      impact: 'Wrong-pane mutation.',
      evidence: [{ kind: 'source-trace', reference: 'tools/wta/src/master/mod.rs:20', detail: 'Unbound route.' }],
      proposedFix: 'Restore lookup.',
      validation: 'Original PR reviewer owns build/test validation.',
      fixDisposition: { state: 'proposed', reason: 'Source-reviewed proposal; not built or tested.' },
    }],
    patch: [{ path: 'tools/wta/src/master/mod.rs', summary: 'Restore owner-bound lookup.' }],
  };
  const validated = validateReport(candidate, current);
  const nestedExtras = JSON.parse(JSON.stringify(candidate));
  for (const object of [
    ...nestedExtras.checks, nestedExtras.review, ...nestedExtras.findings,
    ...nestedExtras.findings.flatMap(finding => [...finding.evidence, finding.fixDisposition]),
    ...nestedExtras.patch,
  ]) {
    Object.assign(object, JSON.parse('{"extra":{"password":"synthetic_credential_material_123456"},"__proto__":{"shadow":true},"constructor":{"prototype":{"shadow":true}}}'));
  }
  assert.deepEqual(validateReport(nestedExtras, current), validated);
  assert.throws(() => validateReport({ ...candidate, extra: {} }, current), /unsupported fields/);
  validatePatch(validated, ['tools/wta/src/master/mod.rs'], PATCH_TEXT, current);
  validateQueuedOutput(validated, { items: [{ type: 'noop', message: SECURITY_NOOP_MESSAGE }], errors: [] });
  assert.throws(() => validateQueuedOutput(validated, { items: [{ type: 'push_to_pull_request_branch' }] }), /noop/);

  const proposal = structuredClone(candidate);
  proposal.checks = [candidate.checks[0]];
  assert.equal(validateReport(proposal, current).findings[0].fixDisposition.state, 'proposed');
  assert.equal(validateProposal(proposal, current).findings[0].fixDisposition.state, 'proposed');
  for (const status of ['skipped', 'blocked']) {
    const untested = structuredClone(proposal);
    untested.checks.push({ name: 'wta-tests', status, evidence: 'Tests have not run; original PR reviewer owns validation.' });
    assert.equal(publicationDecision(validateReport(untested, current)), 'push');
  }
  assert.throws(() => validateProposal({ ...proposal, extra: {} }, current), /unsupported fields/);
  const pending = structuredClone(proposal);
  pending.review = {
    status: 'pending', reviewer: 'security-repair-verifier',
    evidence: 'Trusted driver must launch the independent reviewer.',
  };
  assert.equal(validateCandidate(pending, current).review.status, 'pending');
  assert.throws(() => validateCandidate({ ...pending, extra: {} }, current), /unsupported fields/);
  assert.throws(() => validateCandidate(proposal, current), /review|pending|source-pass/i);
  assert.throws(() => validateCandidate(candidate, current), /review|pending|source-pass/i);
  assert.throws(() => validateCandidate(pending, scope('fork')), /same-repository|repair/i);
  assert.throws(() => validateProposal(pending, current), /review/i);
  assert.throws(() => validateReport(pending, current), /review|disposition/i);
  const pendingReportRoot = mkdtempSync(join(tmpdir(), 'ghaw-pending-review-'));
  try {
    const pendingReportPath = join(pendingReportRoot, 'report.json');
    writeFileSync(pendingReportPath, 'original');
    assert.throws(() => submitSecurityReport(JSON.stringify(proposal), current, pendingReportPath), /model submission cannot claim trusted independent SOURCE_PASS/);
    assert.equal(readFileSync(pendingReportPath, 'utf8'), 'original');
    assert.equal(submitSecurityReport(JSON.stringify(pending), current, pendingReportPath).accepted, true);
    assert.equal(JSON.parse(readFileSync(pendingReportPath, 'utf8')).review.status, 'pending');
  } finally {
    rmSync(pendingReportRoot, { recursive: true, force: true });
  }
  const prematurePass = structuredClone(proposal);
  prematurePass.checks.push({ name: 'wta-tests', status: 'pass', headSha: HEAD, evidence: 'local command: untrusted cargo test claim (exit 0)' });
  assert.throws(() => validateProposal(prematurePass, current), /cannot claim passing/);
  assert.throws(() => validateReport(prematurePass, current), /cannot claim build or test validation/);
  assert.throws(() => validateProposal(proposal, scope('fork')), /same-repository/);
  const mixedProposalScope = structuredClone(current);
  mixedProposalScope.changedFiles.push({ status: 'M', path: '.github/workflows/build.yml' });
  assert.throws(() => validateProposal(proposal, mixedProposalScope), /non-WTA-source/);
  const sourceRejected = structuredClone(proposal);
  sourceRejected.review.status = 'fail';
  assert.throws(() => validateProposal(sourceRejected, current), /independent security review/);
  validatePatch(validated, ['tools/wta/src/master/mod.rs'], PATCH_TEXT, current);
  assert.throws(() => validatePatch(validated, ['tools/wta/src/master/mod.rs'], `${PATCH_TEXT}changed`, current), /patch|digest|hunk/);
  const failedReview = structuredClone(proposal);
  failedReview.review.status = 'fail';
  assert.throws(() => validateReport(failedReview, current), /independent security review/);
  const staleReview = structuredClone(proposal);
  staleReview.review.headSha = BASE;
  assert.throws(() => validateReport(staleReview, current), /independent SOURCE_PASS/);
  const mediumProposal = structuredClone(proposal);
  mediumProposal.findings[0].severity = 'medium';
  assert.throws(() => validateReport(mediumProposal, current), /invalid fix disposition/);
  const weakProposal = structuredClone(proposal);
  weakProposal.findings[0].confidence = 'medium';
  assert.throws(() => validateReport(weakProposal, current), /high confidence and strong evidence/);
  const finalReport = validateReport(proposal, current);
  validatePatch(finalReport, ['tools/wta/src/master/mod.rs'], PATCH_TEXT, current);
  assert.equal(proposal.findings[0].fixDisposition.state, 'proposed');
  assert.equal(publicationDecision(finalReport), 'push');
  const fixedClaim = structuredClone(proposal);
  fixedClaim.findings[0].fixDisposition.state = 'fixed';
  assert.throws(() => validateReport(fixedClaim, current), /fix disposition/);
});

test('native report templates preserve immutable identity and cannot pass untouched', () => {
  for (const current of [scope('fork'), repairScope()]) {
    const template = createReportTemplate(current);
    for (const key of ['version', 'prNumber', 'baseSha', 'headSha', 'scopeSha256', 'repositoryRelation', 'mode']) {
      assert.equal(template[key], current[key]);
    }
    assert.throws(() => validateReport(template, current), /summary/);
    template.summary = 'Reviewed every applicable hunk; no introduced regression found.';
    assert.doesNotThrow(() => validateReport(template, current));
    assert.throws(
      () => validateReport({ ...template, mode: current.mode === 'guide' ? 'repair' : 'guide' }, current),
      /identity/,
    );
  }
  assert.throws(() => createReportTemplate({}), /immutable scope/);
});

test('report envelope rejects unknown JSON fields before text validation without reflecting input', () => {
  for (const input of [null, [], true, 1, 'report']) {
    assert.throws(() => validateReport(input, scope()), /report envelope is invalid/);
  }
  const payloads = [
    { extra: { nested: { authorization: 'Bearer synthetic_credential_material_123456' } } },
    { harmlessMetadata: 'innocuous' },
    JSON.parse('{"__proto__":{"prNumber":999}}'),
    { constructor: { prototype: { headSha: BASE } } },
    { prototype: { scopeSha256: '0'.repeat(64) } },
    { 'password=synthetic_credential_material_123456': 'untrusted' },
  ];
  for (const extra of payloads) {
    const input = JSON.parse(JSON.stringify({ ...report(), ...extra }));
    assert.throws(() => validateReport(input, scope()), {
      message: 'report envelope contains unsupported fields',
    });
    input.summary = '';
    assert.throws(() => validateReport(input, scope()), {
      message: 'report envelope contains unsupported fields',
    });
  }
  const inheritedIdentity = report();
  delete inheritedIdentity.headSha;
  Object.setPrototypeOf(inheritedIdentity, { headSha: HEAD });
  assert.throws(() => validateReport(inheritedIdentity, scope()), /report envelope is invalid/);
  for (const key of ['prNumber', 'baseSha', 'headSha', 'scopeSha256', 'repositoryRelation', 'mode']) {
    const shadowed = report();
    shadowed[key] = key === 'prNumber' ? 999 : 'shadowed';
    assert.throws(() => validateReport(JSON.parse(JSON.stringify(shadowed)), scope()), /immutable scope|identity/);
  }
});

test('native submission leaves destination bytes unchanged on rejected report envelopes', () => {
  const root = mkdtempSync(join(tmpdir(), '.security-report-envelope-'));
  try {
    const path = join(root, 'report.json');
    for (const current of [scope('fork'), repairScope()]) {
      const initialized = Buffer.from(`${JSON.stringify(createReportTemplate(current), null, 2)}\n`);
      writeFileSync(path, initialized);
      const valid = { ...createReportTemplate(current), summary: 'Reviewed immutable source.', summaryMarkdown: SUMMARY_MD };
      for (const extra of [
        { extra: { nested: { password: 'synthetic_credential_material_123456' } } },
        { harmlessMetadata: true },
        JSON.parse('{"__proto__":{"mode":"guide"}}'),
        { constructor: { prototype: { prNumber: 999 } } },
        { prototype: { headSha: BASE } },
      ]) {
        assert.throws(() => submitSecurityReport(JSON.stringify({ ...valid, ...extra }), current, path), {
          message: 'report envelope contains unsupported fields',
        });
        assert.deepEqual(readFileSync(path), initialized);
      }
      for (const key of ['prNumber', 'baseSha', 'headSha', 'scopeSha256', 'repositoryRelation', 'mode']) {
        const shadowed = { ...valid, [key]: key === 'prNumber' ? 999 : 'shadowed' };
        assert.throws(() => submitSecurityReport(JSON.stringify(shadowed), current, path), /immutable scope|identity/);
        assert.deepEqual(readFileSync(path), initialized);
      }
      assert.equal(submitSecurityReport(JSON.stringify(valid), current, path).accepted, true);
      const saved = JSON.parse(readFileSync(path, 'utf8'));
      assert.deepEqual(saved, validateReport(valid, current));
      assert.deepEqual(Object.keys(saved), Object.keys(valid));
    }
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
});

test('proposal-only final validation rejects every unsupported passing build or test check', () => {
  const current = repairScope();
  const claimed = {
    ...createReportTemplate(current),
    summary: 'Reviewed immutable source and proposed validation evidence.',
    checks: [
      { name: 'deterministic-scope', status: 'pass', headSha: HEAD, evidence: 'Immutable diff classified.' },
      { name: 'wta-tests', status: 'pass', headSha: HEAD, evidence: 'local command: untrusted claim (exit 0)' },
    ],
  };

  for (const name of ['wta-tests', 'native-windows', 'cpp-audit-mode', 'manual-review']) {
    const input = structuredClone(claimed);
    input.checks[1].name = name;
    for (const validate of [validateCandidate, validateProposal, validateReport]) {
      assert.throws(() => validate(input, current), /cannot claim (?:passing|build or test validation)/);
    }
    input.checks[1].status = 'skipped';
    delete input.checks[1].headSha;
    input.checks[1].evidence = 'Not built or tested by this workflow.';
    assert.doesNotThrow(() => validateReport(input, current));
  }
});

test('automatic repair accepts only modifications to existing WTA Rust source', () => {
  assert.doesNotThrow(() => validateRepairScope(repairScopeWithStatus('M')));
  for (const status of ['A', 'D', 'T', 'U', 'X', 'B']) {
    assert.throws(
      () => validateRepairScope(repairScopeWithStatus(status)),
      new RegExp(`${status}:tools/wta/src/master/mod.rs`),
    );
  }
  assert.throws(
    () => validateRepairScope(buildScope(
      BASE,
      HEAD,
      17,
      'same-repo',
      'R100\0tools/wta/src/old.rs\0tools/wta/src/master/mod.rs\0',
      BASE,
      'repair',
    )),
    /R100:tools\/wta\/src\/master\/mod.rs/,
  );
  assert.throws(
    () => validateRepairScope(buildScope(
      BASE, HEAD, 17, 'same-repo',
      'C100\0tools/wta/src/old.rs\0tools/wta/src/master/mod.rs\0',
      BASE, 'repair',
    )),
    /C100:tools\/wta\/src\/master\/mod.rs/,
  );
});

test('whole repair scope rejects missing, duplicate and non-regular immutable tree entries', () => {
  for (const field of ['baseMode', 'headMode', 'baseType', 'headType']) {
    const current = repairScope();
    current.immutableHunks[1][field] = field.endsWith('Mode') ? '120000' : 'commit';
    assert.throws(() => validateRepairScope(current), /immutable regular 100644/);
  }
  for (const variant of ['missing', 'duplicate']) {
    const current = repairScope();
    if (variant === 'missing') current.immutableHunks.pop();
    else current.immutableHunks.push(structuredClone(current.immutableHunks[0]));
    assert.throws(() => validateRepairScope(current), /immutable regular 100644/);
  }
});

test('real Git mode-only and existing symlink/executable modifications block unrelated production repair before writes', () => {
  const root = mkdtempSync(join(tmpdir(), '.scope-tree-modes-'));
  const production = 'tools/wta/src/master/mod.rs';
  const unrelated = 'tools/wta/src/logging.rs';
  const git = (args, input) => execFileSync('git', args, { cwd: root, encoding: 'utf8', input, timeout: 30_000 }).trim();
  try {
    git(['init', '--quiet']);
    git(['config', 'user.name', 'Local contract fixture']);
    git(['config', 'user.email', 'fixture@example.invalid']);
    git(['config', 'core.autocrlf', 'false']);
    mkdirSync(join(root, 'tools', 'wta', 'src', 'master'), { recursive: true });
    writeFileSync(join(root, production), 'workspace sentinel\n');
    writeFileSync(join(root, unrelated), 'unrelated sentinel\n');
    const stage = (path, mode, bytes) => {
      const blob = git(['hash-object', '-w', '--stdin'], bytes);
      git(['update-index', '--add', '--cacheinfo', mode, blob, path]);
    };
    for (const [baseMode, headMode, sameBytes] of [
      ['100644', '100755', true], ['100755', '100755', false], ['120000', '120000', false],
    ]) {
      stage(production, '100644', 'base route\n');
      stage(unrelated, baseMode, 'base target\n');
      git(['commit', '--quiet', '-m', `Fixture base ${baseMode}`]);
      const base = git(['rev-parse', 'HEAD']);
      stage(production, '100644', 'changed route\n');
      stage(unrelated, headMode, sameBytes ? 'base target\n' : 'changed target\n');
      git(['commit', '--quiet', '-m', `Fixture head ${headMode}`]);
      const head = git(['rev-parse', 'HEAD']);
      const raw = execFileSync('git', ['diff', '--name-status', '-z', base, head], { cwd: root, encoding: 'utf8', timeout: 30_000 });
      const inputs = buildScope(base, head, 17, 'same-repo', raw, base, 'repair');
      assert(inputs.changedFiles.every(file => file.status === 'M'));
      const metadata = readImmutableHunks(inputs, root);
      const current = buildScope(base, head, 17, 'same-repo', raw, base, 'repair', metadata);
      const changedMode = metadata.find(file => file.path === unrelated);
      assert.equal(changedMode.baseMode, baseMode);
      assert.equal(changedMode.headMode, headMode);
      const originalIndex = readFileSync(join(root, '.git', 'index'));
      const originalBytes = readFileSync(join(root, production));
      assert.throws(() => validateRepairScope(current), /immutable regular 100644.*logging.rs/);
      assert.throws(() => validateCandidate(repairCandidate(current, production), current), /immutable regular 100644/);
      assert.throws(() => writeSecurityRepair(current, root, production, 'replacement\n'), /immutable regular 100644/);
      assert.deepEqual(readFileSync(join(root, production)), originalBytes);
      assert.deepEqual(readFileSync(join(root, '.git', 'index')), originalIndex);
      const normalized = metadata.map(file => ({ ...file, ...REGULAR_TREE_MODES }));
      assert.notEqual(buildScope(base, head, 17, 'same-repo', raw, base, 'repair', normalized).scopeSha256, current.scopeSha256);
    }
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
});

test('trusted repair staging rejects symlinks and mode changes', () => {
  const root = join(tmpdir(), `ghaw-security-${process.pid}-${Date.now()}`);
  test.after(() => rmSync(root, { recursive: true, force: true }));
  const source = join(root, 'source');
  const target = join(root, 'target');
  const relative = 'tools/wta/src/master/mod.rs';
  mkdirSync(join(source, 'tools/wta/src/master'), { recursive: true });
  mkdirSync(join(target, 'tools/wta/src/master'), { recursive: true });
  writeFileSync(join(source, relative), 'safe\n');
  writeFileSync(join(target, relative), 'base\n');
  const candidate = { patch: [{ path: relative }] };
  if (process.platform !== 'win32') {
    chmodSync(join(source, relative), 0o755);
    assert.throws(() => stageRepairFiles(candidate, source, target), /file mode/);
    chmodSync(join(source, relative), 0o644);
  }
  writeFileSync(join(source, 'link-target'), 'unsafe\n');
  unlinkSync(join(source, relative));
  symlinkSync(join(source, 'link-target'), join(source, relative));
  assert.throws(() => stageRepairFiles(candidate, source, target), /symlink|regular tracked file/);
});

test('trusted repair staging rejects symlinked source ancestors', () => {
  const root = join(tmpdir(), `ghaw-security-parent-${process.pid}-${Date.now()}`);
  test.after(() => rmSync(root, { recursive: true, force: true }));
  const source = join(root, 'source');
  const target = join(root, 'target');
  const outside = join(root, 'outside');
  const relative = 'tools/wta/src/master/mod.rs';
  mkdirSync(source, { recursive: true });
  mkdirSync(join(target, 'tools/wta/src/master'), { recursive: true });
  mkdirSync(join(outside, 'wta/src/master'), { recursive: true });
  writeFileSync(join(outside, 'wta/src/master/mod.rs'), 'outside\n');
  writeFileSync(join(target, relative), 'base\n');
  symlinkSync(outside, join(source, 'tools'), 'junction');
  assert.throws(
    () => stageRepairFiles({ patch: [{ path: relative }] }, source, target),
    /symlink or reparse-point ancestor/,
  );
});

test('rejects a fixed finding even when deterministic source inspection passed', () => {
  const current = repairScope();
  const candidate = {
    ...report(),
    scopeSha256: current.scopeSha256,
    mode: 'repair',
    checks: [
      { name: 'deterministic-scope', status: 'pass', headSha: HEAD, evidence: 'Immutable diff classified.' },
    ],
    findings: [{
      rule: 'session-route-target-binding',
      severity: 'high',
      confidence: 'high',
      category: 'session-routing',
      file: 'tools/wta/src/master/mod.rs',
      startLine: 20,
      endLine: 24,
      observed: 'Changed routing bypasses owner binding.',
      expected: 'Preserve owner binding.',
      impact: 'Wrong-pane mutation.',
      evidence: [{ kind: 'source-trace', reference: 'tools/wta/src/master/mod.rs:20', detail: 'Unbound route.' }],
      proposedFix: 'Restore lookup.',
      validation: 'No applicable executable validation.',
      fixDisposition: { state: 'fixed', reason: 'Claimed fixed.' },
    }],
    patch: [{ path: 'tools/wta/src/master/mod.rs', summary: 'Restore lookup.' }],
  };
  assert.throws(() => validateReport(candidate, current), /fix disposition/);
});

test('rejects patch paths without a matching proposed finding', () => {
  const current = repairScope();
  const candidate = {
    ...report(),
    scopeSha256: current.scopeSha256,
    mode: 'repair',
    checks: [
      { name: 'deterministic-scope', status: 'pass', headSha: HEAD, evidence: 'Immutable diff classified.' },
    ],
    review: {
      status: 'source-pass',
      reviewer: 'security-repair-verifier',
      headSha: HEAD,
      patchSha256: PATCH_SHA256,
      evidence: 'Independent exact-patch source review returned SOURCE_PASS.',
    },
    findings: [{
      rule: 'session-route-target-binding',
      severity: 'high',
      confidence: 'high',
      category: 'session-routing',
      file: 'tools/wta/src/master/mod.rs',
      startLine: 20,
      endLine: 24,
      observed: 'Changed routing bypasses owner binding.',
      expected: 'Preserve owner binding.',
      impact: 'Wrong-pane mutation.',
      evidence: [{ kind: 'source-trace', reference: 'tools/wta/src/master/mod.rs:20', detail: 'Unbound route.' }],
      proposedFix: 'Restore lookup.',
      validation: 'Original PR reviewer owns build/test validation.',
      fixDisposition: { state: 'proposed', reason: 'Source-approved proposal; tests have not run.' },
    }],
    patch: [
      { path: 'tools/wta/src/master/mod.rs', summary: 'Restore owner-bound lookup.' },
      { path: 'tools/wta/src/logging.rs', summary: 'Unrelated extra edit.' },
    ],
  };
  assert.throws(() => validateReport(candidate, current), /has no proposed finding/);
});

test('automatic repairs are limited to WTA Rust source', () => {
  const current = repairScope();
  const candidate = {
    ...report(),
    scopeSha256: current.scopeSha256,
    mode: 'repair',
    findings: [],
    patch: [{ path: 'src/cascadia/TerminalApp/TerminalPage.cpp', summary: 'Not eligible for automatic repair.' }],
  };
  assert.throws(() => validateReport(candidate, current), /automatic-fix allowlist/);
  validateRepairScope(repairScope());
  const mixedScope = repairScope();
  mixedScope.changedFiles.push({ status: 'M', path: '.github/workflows/build.yml', domains: ['workflow-credentials'] });
  assert.throws(
    () => validateRepairScope(mixedScope),
    /non-WTA-source paths/,
  );
});

test('rejects fixed HIGH, stale SHA, malformed output, and publication overflow', () => {
  const high = report({
    findings: [{
      rule: 'session-route-target-binding',
      severity: 'high',
      confidence: 'high',
      category: 'session-routing',
      file: 'tools/wta/src/master/mod.rs',
      startLine: 20,
      endLine: 24,
      observed: 'Changed routing bypasses owner binding.',
      expected: 'Preserve owner binding.',
      impact: 'Wrong-pane mutation.',
      evidence: [{ kind: 'source-trace', reference: 'tools/wta/src/master/mod.rs:20', detail: 'Unbound route.' }],
      proposedFix: 'Restore lookup.',
      validation: 'Run wrong-session test.',
      fixDisposition: { state: 'fixed', reason: 'Claimed fixed.' },
    }],
    patch: [],
  });
  assert.throws(() => validateReport(high, scope()), /fix disposition/);
  assert.throws(() => validateReport({ ...report(), headSha: '3'.repeat(40) }, scope()), /headSha/);
  assert.throws(() => validateReport({ version: 1 }, scope()));
  assert.throws(() => validateReport({ ...report(), findings: Array(21).fill({}) }, scope()), /at most 20/);
});

function tableFinding(rule, severity = 'high', state = 'blocked', overrides = {}) {
  return {
    rule, severity, confidence: 'high', category: 'session-routing',
    file: 'tools/wta/src/master/mod.rs', startLine: 20, endLine: 24,
    observed: 'Changed route bypasses owner binding.', expected: 'Bind requests to the owning session.',
    impact: 'Wrong-session mutation.', proposedFix: 'Restore owner binding.',
    evidence: [{ kind: 'source-trace', reference: 'tools/wta/src/master/mod.rs:20-24', detail: 'Changed route uses an unbound target.' }],
    validation: 'Run the focused owner-binding test.',
    fixDisposition: { state, reason: state === 'blocked' ? 'No source-approved repair is available.' : 'Original PR reviewer owns build/test validation.' },
    ...overrides,
  };
}

test('agent-authored Markdown is preserved verbatim rather than rebuilt from structured findings', () => {
  const authored = SUMMARY_MD + '\nAgent-authored context: literal | cells, `quoted code`, and a deliberate trailing newline.\n';
  const validated = validateReport(report({ summaryMarkdown: authored }), scope());
  assert.equal(validated.summaryMarkdown, authored);
  assert.equal(validateSummaryMarkdown(validated), authored);
  const without = report();
  delete without.summaryMarkdown;
  assert.doesNotThrow(() => validateReport(without, scope()), 'pure structural validation permits absent Markdown');
  assert.throws(() => validateSummaryMarkdown(validateReport(without, scope())), /Markdown|markdown|summary/);
  for (const summaryMarkdown of ['', 'x'.repeat(10 * 1024 + 1), 'token=abcdefghijklmnopqrstuvwxyz123456', 'bad\0text']) {
    assert.throws(() => validateSummaryMarkdown({ ...validated, summaryMarkdown }));
  }
});

test('authored proposal Markdown requires exactly one known token for each proposed finding', () => {
  const current = repairScope();
  const candidate = {
    ...report(), mode: 'repair', scopeSha256: current.scopeSha256, summaryMarkdown: PROPOSAL_MD,
    review: { status: 'source-pass', reviewer: 'security-repair-verifier', headSha: HEAD,
      patchSha256: PATCH_SHA256, evidence: 'Independent source review; tests have not run.' },
    findings: [tableFinding('proposal-token', 'high', 'proposed')],
    patch: [{ path: 'tools/wta/src/master/mod.rs', summary: 'Restore owner binding.' }],
  };
  const validated = validateReport(candidate, current);
  assert.equal(validateSummaryMarkdown(validated), PROPOSAL_MD);
  assert(!validated.summaryMarkdown.includes('Fixed and validated'));
  assert.equal(validated.summaryMarkdown.split('Proposed fixes are not built or tested by this workflow.').length - 1, 1);
  for (const summaryMarkdown of [
    PROPOSAL_MD.replace('{{commit:1}}', '—'),
    PROPOSAL_MD.replace('{{commit:1}}', '{{commit:2}}'),
    PROPOSAL_MD.replace('{{commit:1}}', '{{commit:0}}'),
    PROPOSAL_MD.replace('{{commit:1}}', '{{commit:01}}'),
    `${PROPOSAL_MD}\n{{commit:1}}`,
    `${PROPOSAL_MD}\n{{commit:unknown}}`,
  ]) assert.throws(() => validateSummaryMarkdown({ ...validated, summaryMarkdown }), /placeholder|token|commit/);
  assert.throws(() => validateSummaryMarkdown(validateReport(report({ summaryMarkdown: PROPOSAL_MD }), scope())), /placeholder|token|commit/);
});

test('native report submission requires authored Markdown and preserves its bytes atomically', () => {
  const root = mkdtempSync(join(tmpdir(), '.authored-markdown-'));
  const path = join(root, 'report.json');
  const input = report();
  delete input.summaryMarkdown;
  try {
    writeFileSync(path, 'original');
    assert.throws(() => submitSecurityReport(JSON.stringify(input), scope(), path), /Markdown|markdown|summary/);
    assert.equal(readFileSync(path, 'utf8'), 'original');
    assert.equal(submitSecurityReport(JSON.stringify(input), scope(), path, SUMMARY_MD).accepted, true);
    assert.equal(JSON.parse(readFileSync(path, 'utf8')).summaryMarkdown, SUMMARY_MD);
    assert.throws(() => submitSecurityReport(JSON.stringify(input), scope(), path, 'x'.repeat(10 * 1024 + 1)));
    assert.equal(JSON.parse(readFileSync(path, 'utf8')).summaryMarkdown, SUMMARY_MD);
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
});

test('empty findings retain explicitly skipped, failed, and blocked structured checks', () => {
  const input = report({
    checks: [
      ...report().checks,
      { name: 'wta-tests', status: 'fail', evidence: 'Focused test failed (exit 1).' },
      { name: 'cpp-audit-mode', status: 'blocked', evidence: 'Required toolchain is unavailable.' },
    ],
  });
  const validated = validateReport(input, scope());
  assert.equal(validated.findings.length, 0);
  assert.deepEqual(validated.checks.map(check => check.status), ['pass', 'skipped', 'fail', 'blocked']);
});

test('candidate disposition cannot claim Fixed or promote proposed source review into test validation', () => {
  const current = repairScope();
  const input = {
    ...report(), scopeSha256: current.scopeSha256, mode: 'repair',
    checks: report().checks,
    review: { status: 'pending', reviewer: 'security-repair-verifier', evidence: 'Independent source review has not run.' },
    findings: [tableFinding('proposed-owner-binding', 'high', 'proposed')],
    patch: [{ path: 'tools/wta/src/master/mod.rs', summary: 'Restore binding.' }],
  };
  const validated = validateCandidate(input, current);
  assert.equal(validated.findings[0].fixDisposition.state, 'proposed');
  assert.equal(validated.review.status, 'pending');
  input.findings[0].fixDisposition.state = 'fixed';
  assert.throws(() => validateCandidate(input, current), /fix disposition/);
  const stale = report({ findings: [tableFinding('stale-fixed', 'high', 'fixed')] });
  assert.throws(() => validateReport(stale, scope()), /fix disposition/);
});

test('finding evidence rejects secret-bearing diagnostics', () => {
  const input = report({ findings: [tableFinding('secret-evidence', 'medium', 'advice-only')] });
  input.findings[0].evidence[0].detail = 'token=abcdefghijklmnopqrstuvwxyz123456';
  assert.throws(() => validateReport(input, scope()), /secret material/);
});

test('analysis workers require noop output', () => {
  const noFindings = validateReport(report({}, 'fork'), scope('fork'));
  validateQueuedOutput(noFindings, { items: [{ type: 'noop', message: SECURITY_NOOP_MESSAGE }], errors: [] });
  assert.throws(() => validateQueuedOutput(noFindings, { items: [{ type: 'add_comment' }] }), /noop/);
});

test('fork findings remain noop until trusted controller publication', () => {
  const candidate = validateReport(report({
    findings: [{
      rule: 'diagnostic-metadata-overcollection',
      severity: 'medium',
      confidence: 'high',
      category: 'secret-handling',
      file: 'tools/wta/src/logging.rs',
      startLine: 10,
      endLine: 12,
      observed: 'The changed diagnostic records complete provider configuration.',
      expected: 'Log only non-sensitive identifiers.',
      impact: 'Diagnostics can expose sensitive configuration.',
      evidence: [{ kind: 'source-trace', reference: 'tools/wta/src/logging.rs:10-12', detail: 'The full structure reaches tracing.' }],
      proposedFix: 'Record a bounded identifier instead.',
      validation: 'Add a redaction test and run the focused WTA test.',
      fixDisposition: { state: 'advice-only', reason: 'Medium findings are not automatically fixed.' },
    }],
  }, 'fork'), scope('fork'));
  validateQueuedOutput(candidate, { items: [{ type: 'noop', message: SECURITY_NOOP_MESSAGE }], errors: [] });
  assert.throws(() => validateQueuedOutput(candidate, { items: [{ type: 'add_comment' }] }), /noop/);
  const exoticPath = 'tools/wta/src/a`[click](https:evil.example).rs';
  const exoticScope = buildScope(BASE, HEAD, 17, 'fork', `M\0${exoticPath}\0`);
  const exoticReport = structuredClone(candidate);
  exoticReport.scopeSha256 = exoticScope.scopeSha256;
  exoticReport.findings[0].file = exoticPath;
  assert.equal(validateReport(exoticReport, exoticScope).findings[0].file, exoticPath);
});

test('rejects secret-like diagnostic evidence and unsupported passing checks', () => {
  assert.throws(() => validateReport(report({
    checks: [
      { name: 'deterministic-scope', status: 'pass', headSha: HEAD, evidence: 'Immutable diff classified.' },
      { name: 'wta-tests', status: 'pass', headSha: HEAD, evidence: 'Everything looked green.' },
    ],
  }), scope()), /cannot claim build or test validation/);
  assert.throws(() => validateReport(report({
    checks: [
      { name: 'deterministic-scope', status: 'pass', headSha: HEAD, evidence: 'Immutable diff classified.' },
      { name: 'wta-tests', status: 'pass', headSha: HEAD, evidence: 'https://github.com/other/repo/actions/runs/123' },
    ],
  }), scope()), /cannot claim build or test validation/);
  assert.throws(() => validateReport(report({
    summary: 'token=abcdefghijklmnopqrstuvwxyz123456',
  }), scope()), /secret material/);
  for (const summary of [
    'Bearer abcdefghijklmnopqrstuvwxyz123456',
    'session_capability=abcdefghijklmnopqrstuvwxyz123456',
    'mcp-token: abcdefghijklmnopqrstuvwxyz123456',
    '{"session_capability":"abcdefghijklmnopqrstuvwxyz123456"}',
    '{"authorization":"Bearer abcdefghijklmnopqrstuvwxyz123456"}',
  ]) {
    assert.throws(() => validateReport(report({ summary }), scope()), /secret material/);
  }
});

test('native CLI and bounded data-only report submission work end to end', () => {
  const root = mkdtempSync(join(tmpdir(), 'ghaw-security-native-replay-'));
  const workspace = join(root, 'checkout');
  mkdirSync(workspace);
  const validator = fileURLToPath(new URL('./security-review.mjs', import.meta.url));
  const invoke = (...args) => spawnSync(process.execPath, [validator, ...args], {
    cwd: workspace, encoding: 'utf8', timeout: 30_000,
  });

  const git = (...args) => execFileSync('git', args, {
    cwd: workspace, encoding: 'utf8', timeout: 30_000,
  }).trim();
  try {
    git('init', '--quiet');
    git('config', 'user.name', 'Local contract fixture');
    git('config', 'user.email', 'fixture@example.invalid');
    mkdirSync(join(workspace, 'tools', 'wta', 'src'), { recursive: true });
    const source = join(workspace, 'tools', 'wta', 'src', 'routing.rs');
    writeFileSync(source, 'fn route() { /* owner-bound base */ }\n');
    git('add', '.');
    git('commit', '--quiet', '-m', 'Local fixture base');
    const base = git('rev-parse', 'HEAD');
    writeFileSync(source, 'fn route() { /* changed route for review */ }\n');
    git('add', '.');
    git('commit', '--quiet', '-m', 'Local fixture head');
    const head = git('rev-parse', 'HEAD');
    const readScope = buildScope(base, head, 17, 'fork', 'M\0tools/wta/src/routing.rs\0');
    assert.match(readSecurityDiff(readScope, ['tools/wta/src/routing.rs'], workspace), /changed route for review/);
    assert.match(readSecuritySource(readScope, 'head', 'tools/wta/src/routing.rs', 1, 1, workspace), /^1: fn route/);
    assert.throws(() => readSecuritySource(readScope, 'HEAD; arbitrary-command', 'tools/wta/src/routing.rs', 1, 1, workspace), /immutable base\/head/);
    assert.throws(() => readSecuritySource(readScope, 'head', '../escape', 1, 1, workspace), /normalized/);
    assert.throws(() => readSecuritySource(readScope, 'head', 'tools/wta/src/routing.rs', 1, 801, workspace), /at most 800/);
    assert.equal(readSecurityDiff(readScope, ['--ext-diff'], workspace), '');
    assert.throws(() => inspectSecurityRepair(readScope, workspace), /not available/);
    // Keep report artifacts outside the checkout, as on the hosted runner.
    const artifacts = join(root, 'artifacts');
    mkdirSync(artifacts);
    const writerInputs = buildScope(base, head, 17, 'same-repo',
      'M\0tools/wta/src/routing.rs\0', base, 'repair');
    const writerScope = buildScope(base, head, 17, 'same-repo',
      'M\0tools/wta/src/routing.rs\0', base, 'repair', readImmutableHunks(writerInputs, workspace));
    assert.throws(() => writeSecurityRepair(readScope, workspace, 'tools/wta/src/routing.rs', 'x'), /same-repository/);
    assert.throws(() => writeSecurityRepair(writerScope, workspace, '.github/workflows/review.yml', 'x'), /only existing/);
    assert.throws(() => writeSecurityRepair(writerScope, workspace, '../outside', 'x'), /normalized/);
    assert.throws(() => writeSecurityRepair(writerScope, workspace, 'tools/wta/src/routing.rs', '\0'), /without NUL/);
    const candidateText = 'fn route() { /* bounded repair candidate */ }\n';
    const repairResult = writeSecurityRepair(writerScope, workspace, 'tools/wta/src/routing.rs', candidateText);
    assert.match(repairResult.patch, /bounded repair candidate/);
    assert.equal(readFileSync(source, 'utf8'), candidateText);
    assert.throws(() => replaceSecurityRepairText(writerScope, workspace, 'tools/wta/src/routing.rs',
      JSON.stringify([{ oldText: 'not present', newText: 'x' }])), /exactly once/);
    assert.equal(readFileSync(source, 'utf8'), candidateText);
    const edits = [{ oldText: 'bounded repair candidate', newText: 'exact-text repaired candidate' }];
    const edited = replaceSecurityRepairText(writerScope, workspace, 'tools/wta/src/routing.rs', JSON.stringify(edits));
    assert.match(edited.patch, /exact-text repaired candidate/);
    assert.throws(() => replaceSecurityRepairText(writerScope, workspace, 'tools/wta/src/routing.rs',
      JSON.stringify([{ oldText: 'exact-text', newText: 'partial' }, { oldText: 'missing', newText: '' }])), /exactly once/);
    assert(readFileSync(source, 'utf8').includes('exact-text'));
    writeSecurityRepair(writerScope, workspace, 'tools/wta/src/routing.rs',
      readSecuritySource(writerScope, 'head', 'tools/wta/src/routing.rs', 1, 1, workspace).replace(/^1: /, '') + '\n');
    git('replace', head, base);
    for (const [relation, mode] of [['fork', 'guide'], ['same-repo', 'repair']]) {
      const scopePath = join(artifacts, `${mode}-scope.json`);
      const reportPath = join(artifacts, `${mode}-report.json`);
      const validated = join(artifacts, `${mode}-validated.json`);
      const summary = join(artifacts, `${mode}-summary.md`);
      const status = join(artifacts, `${mode}-status.txt`);
      let result = invoke('scope', '--base', base, '--head', head, '--pr', '17',
        '--relation', relation, '--mode', mode, '--output', scopePath);
      assert.equal(result.status, 0, result.stderr);
      assert.equal(JSON.parse(readFileSync(scopePath, 'utf8')).changedFiles.length, 1,
        'native immutable scope must ignore runner-configured replacement refs');
      result = invoke('init-report', '--scope', scopePath, '--output', reportPath);
      assert.equal(result.status, 0, result.stderr);
      const validate = () => invoke('validate', '--scope', scopePath, '--report', reportPath,
        '--validated', validated, '--summary', summary, '--status', status);
      result = validate();
      assert.equal(result.status, 1);
      assert.match(result.stderr, /summary/);
      result = invoke('check-report', '--scope', scopePath, '--report', reportPath);
      assert.equal(result.status, 1);
      assert.match(result.stderr, /summary/);
      const current = JSON.parse(readFileSync(scopePath, 'utf8'));
      const completed = JSON.parse(readFileSync(reportPath, 'utf8'));
      completed.summary = 'Reviewed the immutable patch; no regression found.';
      completed.summaryMarkdown = SUMMARY_MD;
      assert.equal(submitSecurityReport(JSON.stringify(completed), current, reportPath).accepted, true);
      result = validate();
      assert.equal(result.status, 0, result.stderr);
      const nativeSummary = readFileSync(summary, 'utf8');
      assert.equal(nativeSummary, completed.summaryMarkdown);
      assert(nativeSummary.includes('| Severity | Status/Fix | Finding | Location | Evidence/Reason | Validation | Commit |'));
      assert(nativeSummary.includes('| — | No findings |'));
      result = invoke('check-report', '--scope', scopePath, '--report', reportPath);
      assert.equal(result.status, 0, result.stderr);
      assert.equal(readFileSync(status, 'utf8'), 'pass\n');
      const queue = join(artifacts, `${mode}-queue.json`);
      writeFileSync(queue, JSON.stringify({ items: [{ type: 'noop', message: SECURITY_NOOP_MESSAGE }], errors: [] }));
      result = invoke('validate-output', '--validated', validated, '--agent-output', queue);
      assert.equal(result.status, 0, result.stderr);
      writeFileSync(queue, JSON.stringify({ items: [{ type: 'add_comment' }], errors: [] }));
      result = invoke('validate-output', '--validated', validated, '--agent-output', queue);
      assert.equal(result.status, 1);
      assert.match(result.stderr, /exactly one noop/);
    }
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
});

test('bounded report submission validates data before writing and rejects symlink destinations', () => {
  const root = mkdtempSync(join(tmpdir(), 'ghaw-security-report-tool-'));
  const path = join(root, 'report.json');
  const current = scope('fork');
  const valid = createReportTemplate(current);
  valid.summaryMarkdown = SUMMARY_MD;
  valid.summary = 'Reviewed immutable source; no introduced security regression.';
  writeFileSync(path, 'original');
  try {
    assert.throws(() => submitSecurityReport(JSON.stringify({ ...valid, summary: 's'.repeat(801) }), current, path), /at most 800/);
    assert.equal(readFileSync(path, 'utf8'), 'original');
    assert.throws(() => submitSecurityReport('x'.repeat(10 * 1024 + 1), current, path), /10 KiB/);
    const result = submitSecurityReport(JSON.stringify(valid), current, path);
    assert.equal(result.accepted, true);
    assert.equal(JSON.parse(readFileSync(path, 'utf8')).headSha, HEAD);
    const target = join(root, 'outside.json');
    writeFileSync(target, 'unchanged');
    unlinkSync(path);
    symlinkSync(target, path);
    assert.throws(() => submitSecurityReport(JSON.stringify(valid), current, path), /regular file/);
    assert.equal(readFileSync(target, 'utf8'), 'unchanged');
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
});

test('repair publication requires the exact reviewed head even after a branch rewind', () => {
  const root = mkdtempSync(join(tmpdir(), 'ghaw-security-publication-race-'));
  const checkout = join(root, 'checkout');
  const remote = join(root, 'remote.git');
  mkdirSync(checkout);
  const git = (...args) => execFileSync('git', args, {
    cwd: checkout, encoding: 'utf8', timeout: 30_000,
  }).trim();
  const updateRemote = sha => git('--git-dir', remote, 'update-ref', 'refs/heads/reviewed', sha);
  try {
    git('init', '--quiet');
    git('init', '--quiet', '--bare', remote);
    git('config', 'user.name', 'Local publication fixture');
    git('config', 'user.email', 'fixture@example.invalid');
    git('remote', 'add', 'origin', remote);
    git('commit', '--quiet', '--allow-empty', '-m', 'Base');
    const base = git('rev-parse', 'HEAD');
    git('commit', '--quiet', '--allow-empty', '-m', 'Reviewed head');
    const reviewed = git('rev-parse', 'HEAD');
    git('push', '--quiet', 'origin', 'HEAD:refs/heads/reviewed');
    git('commit', '--quiet', '--allow-empty', '-m', 'Validated repair');
    const repair = git('rev-parse', 'HEAD');
    git('merge-base', '--is-ancestor', reviewed, repair);
    const publish = () => spawnSync('git', [
      'push', '--quiet', `--force-with-lease=refs/heads/reviewed:${reviewed}`,
      'origin', `${repair}:refs/heads/reviewed`,
    ], { cwd: checkout, encoding: 'utf8', timeout: 30_000 });
    let result = publish();
    assert.equal(result.status, 0, result.stderr);
    assert.equal(git('--git-dir', remote, 'rev-parse', 'refs/heads/reviewed'), repair);
    updateRemote(base);
    // A non-force push alone accepts this race and restores removed history.
    git('push', '--quiet', 'origin', `${repair}:refs/heads/reviewed`);
    updateRemote(base);
    result = publish();
    assert.notEqual(result.status, 0);
    assert.match(result.stderr, /stale info|rejected/);
    assert.equal(git('--git-dir', remote, 'rev-parse', 'refs/heads/reviewed'), base);
    updateRemote(repair);
    result = publish();
    assert.equal(result.status, 0, result.stderr);
    git('commit', '--quiet', '--allow-empty', '-m', 'Concurrent branch advance');
    const advanced = git('rev-parse', 'HEAD');
    git('push', '--quiet', 'origin', `${advanced}:refs/heads/reviewed`);
    result = publish();
    assert.notEqual(result.status, 0);
    assert.equal(git('--git-dir', remote, 'rev-parse', 'refs/heads/reviewed'), advanced);
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
});
