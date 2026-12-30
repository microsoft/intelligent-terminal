import { createHash } from 'node:crypto';
import { execFileSync } from 'node:child_process';
import { lstatSync, mkdirSync, readFileSync, readdirSync, realpathSync, writeFileSync, appendFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { isDeepStrictEqual } from 'node:util';
import {
  SECURITY_REPORT_MAX_BYTES, validateCiWarningProposals, validateDetectorResult,
  validatePublicationRun, validateReport, validateSummaryMarkdown, verifyCiSecurity,
} from './security-review.mjs';

const scopeName = 'security-scope.validated.json';
const reportName = 'security-findings.validated.json';
const warningsName = 'security-ci-warning-dispositions.json';
const files = [scopeName, reportName, warningsName, 'security-summary.md', 'security-status.txt'];
const detectorInputName = 'security-report.md';
const sha256 = bytes => createHash('sha256').update(bytes).digest('hex');
const sha = value => /^[0-9a-f]{40}$/.test(value ?? '');
const positive = value => /^[1-9][0-9]*$/.test(value ?? '');

function readRegular(path, maxSize) {
  const stat = lstatSync(path);
  if (!stat.isFile() || stat.isSymbolicLink() || realpathSync(path) !== resolve(path) || stat.size > maxSize) {
    throw new Error('Invalid hosted Security input file.');
  }
  return new TextDecoder('utf-8', { fatal: true, ignoreBOM: true }).decode(readFileSync(path));
}

export function validateHostedReport(input, scope) {
  if (scope.mode !== 'guide' || scope.repositoryRelation !== 'same-repo' || scope.applicable !== true ||
      input.review?.status !== 'not-required' || !Array.isArray(input.patch) || input.patch.length !== 0 ||
      input.findings?.some(finding => finding.fixDisposition?.state === 'proposed')) {
    throw new Error('Hosted Security accepts only same-repository guidance, not repair proposals.');
  }
  const report = validateReport(input, scope);
  const summary = validateSummaryMarkdown(report);
  if (summary.includes('{{commit:')) throw new Error('Hosted guidance cannot contain commit placeholders.');
  const blocking = report.findings.some(finding => finding.severity === 'high');
  return { report, summary, blocking };
}

export function validateHostedCompletion(completion, scope, reportBytes) {
  if (!isDeepStrictEqual(completion, {
    version: 1, headSha: scope.headSha, scopeSha256: scope.scopeSha256, reportSha256: sha256(reportBytes),
  })) throw new Error('Hosted Security driver completion does not match the report and scope.');
}

function validateIdentity(environment, scope) {
  const { PR_NUMBER, EXPECTED_HEAD_SHA, EXPECTED_BASE_SHA, COMPARISON_BASE_SHA, CI_RUN_ID, CI_RUN_ATTEMPT } = environment;
  if (!positive(PR_NUMBER) || !positive(CI_RUN_ID) || !positive(CI_RUN_ATTEMPT) ||
      ![EXPECTED_HEAD_SHA, EXPECTED_BASE_SHA, COMPARISON_BASE_SHA].every(sha) ||
      scope.prNumber !== Number(PR_NUMBER) || scope.headSha !== EXPECTED_HEAD_SHA ||
      scope.observedBaseSha !== EXPECTED_BASE_SHA || scope.baseSha !== COMPARISON_BASE_SHA) {
    throw new Error('Invalid hosted Security report identity.');
  }
}

function write(directory, name, bytes) {
  writeFileSync(resolve(directory, name), bytes, { flag: 'wx' });
}

export function finalize(scopePath, reportPath, warningsPath, completionPath, output, environment) {
  const scopeBytes = readRegular(scopePath, 1024 * 1024);
  const scope = JSON.parse(scopeBytes);
  validateIdentity(environment, scope);
  const reportBytes = readRegular(reportPath, SECURITY_REPORT_MAX_BYTES);
  const { report, summary, blocking } = validateHostedReport(JSON.parse(reportBytes), scope);
  validateHostedCompletion(JSON.parse(readRegular(completionPath, 1024)), scope, reportBytes);
  const warnings = readRegular(warningsPath, 16 * 1024 * 1024);
  validateCiWarningProposals(warnings, report, scope, environment);
  write(output, scopeName, scopeBytes);
  write(output, reportName, `${JSON.stringify(report, null, 2)}\n`);
  write(output, warningsName, warnings);
  write(output, 'security-summary.md', summary);
  write(output, 'security-status.txt', blocking ? 'blocking\n' : 'pass\n');
}

function repoRequest(repository) {
  if (!/^[\w.-]+\/[\w.-]+$/.test(repository ?? '')) throw new Error('Invalid repository.');
  return path => JSON.parse(execFileSync('gh', ['api', `/repos/${repository}${path ? `/${path}` : ''}`], {
    encoding: 'utf8', timeout: 30_000, maxBuffer: 16 * 1024 * 1024, stdio: ['ignore', 'pipe', 'pipe'],
  }));
}

export function verifyPublicSecurityPull(environment, request = repoRequest(environment.GITHUB_REPOSITORY)) {
  const { GITHUB_REPOSITORY: repository, PR_NUMBER: number, HEAD_REF: ref,
    EXPECTED_HEAD_SHA: head, EXPECTED_BASE_SHA: base } = environment;
  if (!positive(number) || !Number.isSafeInteger(Number(number)) || !sha(head) || !sha(base) || !ref) {
    throw new Error('Invalid hosted Security pull identity.');
  }
  const repo = request('');
  const pr = request(`pulls/${number}`);
  if (repo.visibility !== 'public' || repo.full_name !== repository ||
      pr.number !== Number(number) || pr.state !== 'open' || pr.draft !== false || pr.head?.ref !== ref ||
      pr.head?.sha !== head || pr.base?.sha !== base ||
      [pr.head, pr.base].some(side => side.repo?.id !== repo.id || side.repo?.full_name !== repository) ||
      !Number.isSafeInteger(repo.id) || repo.id < 1) {
    throw new Error('Hosted Security requires the current public same-repository pull.');
  }
}

function detectorBinding(scope, reportBytes, environment) {
  validateIdentity(environment, scope);
  validateHostedReport(JSON.parse(reportBytes), scope);
  const { TRUSTED_SHA, EXPECTED_WORKFLOW_SHA, GITHUB_RUN_ID, GITHUB_RUN_ATTEMPT, GITHUB_REPOSITORY } = environment;
  if (!sha(TRUSTED_SHA) || TRUSTED_SHA !== EXPECTED_WORKFLOW_SHA || !positive(GITHUB_RUN_ID) ||
      GITHUB_RUN_ATTEMPT !== '1' || !/^[\w.-]+\/[\w.-]+$/.test(GITHUB_REPOSITORY ?? '')) {
    throw new Error('Invalid Security detector identity.');
  }
  return {
    version: 3, inputSourceJob: 'detection', repository: GITHUB_REPOSITORY,
    runId: GITHUB_RUN_ID, runAttempt: 1, trustedWorkflowSha: TRUSTED_SHA,
    prNumber: scope.prNumber, headSha: scope.headSha, baseSha: scope.observedBaseSha,
    comparisonBaseSha: scope.baseSha, scopeSha256: scope.scopeSha256, reportSha256: sha256(reportBytes),
  };
}

function nativeInputs(payload, inputs, environment) {
  const scope = JSON.parse(readRegular(resolve(payload, scopeName), 1024 * 1024));
  const report = readRegular(resolve(payload, reportName), SECURITY_REPORT_MAX_BYTES);
  if (inputs && (realpathSync(inputs) !== resolve(inputs) ||
      readdirSync(inputs).some(name => /^aw-.*\.(patch|bundle)$/.test(name)))) {
    throw new Error('Security detection does not permit patch inputs.');
  }
  return { report, binding: detectorBinding(scope, report, environment) };
}

export function stageDetector(payload, inputs, checkpoint, environment) {
  const { report, binding } = nativeInputs(payload, inputs, environment);
  // The native detector treats comment-memory files as untrusted evidence. Its
  // reads them from the read-only input mount without changing bytes.
  const memory = resolve(inputs, 'comment-memory');
  mkdirSync(memory);
  write(memory, detectorInputName, report);
  writeFileSync(checkpoint, JSON.stringify(binding), { flag: 'wx' });
}

export function recordDetector(payload, mountedInputs, checkpoint, verdict, receipt, environment) {
  const { report, binding } = nativeInputs(payload, mountedInputs, environment);
  if (environment.DETECTION_EXECUTION_OUTCOME !== 'success' ||
      !isDeepStrictEqual(JSON.parse(readRegular(checkpoint, 4096)), binding) ||
      readRegular(resolve(mountedInputs, 'comment-memory', detectorInputName), SECURITY_REPORT_MAX_BYTES) !== report) {
    throw new Error('Native detector did not execute on the exact staged Security report.');
  }
  validateDetectorResult(JSON.parse(readRegular(verdict, 4096)));
  writeFileSync(receipt, JSON.stringify({ ...binding, executionOutcome: 'success' }), { flag: 'wx' });
}

export function attestDetector(payload, receipt, proof, environment) {
  const { binding } = nativeInputs(payload, null, environment);
  if (environment.DETECTION_SUCCESS !== 'true' || environment.DETECTION_CONCLUSION !== 'success' ||
      !isDeepStrictEqual(JSON.parse(readRegular(receipt, 4096)), { ...binding, executionOutcome: 'success' })) {
    throw new Error('Missing matching successful Security detector verdict or input receipt.');
  }
  writeFileSync(proof, JSON.stringify({ ...binding, executionOutcome: 'success', conclusionOutcome: 'success' }),
    { flag: 'wx' });
}

function allPages(api, path, key) {
  const result = [];
  for (let page = 1; page <= 20; page++) {
    const batch = api(`${path}?per_page=100&page=${page}`)[key];
    if (!Array.isArray(batch)) break;
    result.push(...batch);
    if (batch.length < 100) return result;
  }
  throw new Error('Invalid hosted Security publication pages.');
}

export function canonicalize(scopePath, artifacts, detectorProofPath, output, environment, request) {
  const repository = environment.GITHUB_REPOSITORY;
  const runId = environment.RUN_ID;
  const workflowSha = environment.EXPECTED_WORKFLOW_SHA;
  if (!/^[\w.-]+\/[\w.-]+$/.test(repository ?? '') || !positive(runId) || !sha(workflowSha)) {
    throw new Error('Invalid hosted Security publication identity.');
  }
  const api = request ?? repoRequest(repository);
  const scopeBytes = readRegular(scopePath, 1024 * 1024);
  const scope = JSON.parse(scopeBytes);
  validateIdentity(environment, scope);
  verifyCiSecurity({ environment, request: api, requirePublic: true });
  const verifyLive = () => verifyPublicSecurityPull(environment, api);
  verifyLive();
  const run = api(`actions/runs/${runId}`);
  if (run.run_attempt !== 1) throw new Error('Hosted Security requires the original worker run attempt.');
  validatePublicationRun(run, allPages(api, `actions/runs/${runId}/attempts/${run.run_attempt}/jobs`, 'jobs'), {
    repository, runId, expectedWorkflowSha: workflowSha, sameRepo: true, dispatchId: environment.DISPATCH_ID,
  }, { reportOnly: true });
  if (!isDeepStrictEqual(readdirSync(artifacts).sort(), [...files].sort())) {
    throw new Error('Unexpected artifact in hosted Security report handoff.');
  }
  if (!isDeepStrictEqual(JSON.parse(readRegular(resolve(artifacts, scopeName), 1024 * 1024)), scope)) {
    throw new Error('Worker scope differs from the controller scope.');
  }
  const reportBytes = readRegular(resolve(artifacts, reportName), SECURITY_REPORT_MAX_BYTES);
  const { report, summary, blocking } = validateHostedReport(JSON.parse(reportBytes), scope);
  const warnings = readRegular(resolve(artifacts, warningsName), 16 * 1024 * 1024);
  validateCiWarningProposals(warnings, report, scope, environment);
  const status = blocking ? 'blocking\n' : 'pass\n';
  if (readRegular(resolve(artifacts, 'security-summary.md'), 10 * 1024) !== summary ||
      readRegular(resolve(artifacts, 'security-status.txt'), 16) !== status) {
    throw new Error('Hosted Security rendering or status differs from the validated report.');
  }
  const proofName = `ghaw-pr-security-detector-proof-${runId}-${run.run_attempt}-${scope.prNumber}`;
  const proofArtifacts = allPages(api, `actions/runs/${runId}/artifacts`, 'artifacts')
    .filter(item => item.name === proofName && !item.expired);
  if (proofArtifacts.length !== 1 || proofArtifacts[0].workflow_run?.id !== run.id ||
      proofArtifacts[0].workflow_run?.head_sha !== workflowSha) throw new Error('Mismatched detector proof artifact.');
  const binding = detectorBinding(scope, reportBytes, { ...environment,
    TRUSTED_SHA: run.head_sha, GITHUB_RUN_ID: String(run.id), GITHUB_RUN_ATTEMPT: String(run.run_attempt),
  });
  if (!isDeepStrictEqual(JSON.parse(readRegular(detectorProofPath, 4096)),
    { ...binding, executionOutcome: 'success', conclusionOutcome: 'success' })) {
    throw new Error('Security detector publication attestation is invalid.');
  }
  verifyLive();
  write(output, 'security-scope.json', scopeBytes);
  write(output, 'security-findings.json', reportBytes);
  write(output, warningsName, warnings);
  write(output, 'security-summary.md', summary);
  write(output, 'security-status.txt', status);
  appendFileSync(environment.GITHUB_OUTPUT, `detector_attested=true\nreview_blocking=${blocking}\n`);
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  try {
    const [command, ...args] = process.argv.slice(2);
    if (command === 'finalize' && args.length === 5) finalize(...args, process.env);
    else if (command === 'canonicalize' && args.length === 4) canonicalize(...args, process.env);
    else if (command === 'verify-public' && args.length === 0) verifyPublicSecurityPull(process.env);
    else if (command === 'stage-detector' && args.length === 3) stageDetector(...args, process.env);
    else if (command === 'record-detector' && args.length === 5) recordDetector(...args, process.env);
    else if (command === 'attest-detector' && args.length === 3) attestDetector(...args, process.env);
    else throw new Error('Invalid hosted Security report command.');
  } catch {
    console.error('Hosted Security report handoff failed.');
    process.exitCode = 1;
  }
}
