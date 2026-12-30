#!/usr/bin/env node

import { createHash } from 'node:crypto';
import { execFileSync, spawnSync } from 'node:child_process';
import { appendFileSync, chmodSync, closeSync, constants, lstatSync, mkdtempSync, openSync, readFileSync, realpathSync, rmSync, writeFileSync } from 'node:fs';
import { resolve, sep } from 'node:path';
import process from 'node:process';
import { fileURLToPath } from 'node:url';

export const SECURITY_REPORT_MAX_BYTES = 64 * 1024;
export const SECURITY_NOOP_MESSAGE = 'Security review complete. See the validated native report.';
export const TRUSTED_GUIDANCE_ROOTS = Object.freeze(['.github', '.agents', 'AGENTS.md', '.mcp.json']);

export function isTrustedGuidancePath(path) {
  return TRUSTED_GUIDANCE_ROOTS.some(root => path === root ||
    (root === '.github' || root === '.agents') && path.startsWith(`${root}/`));
}

const SHA = /^[0-9a-f]{40}$/;
const REPORT_KEYS = new Set([
  'version', 'prNumber', 'baseSha', 'headSha', 'scopeSha256',
  'repositoryRelation', 'mode', 'summary', 'checks', 'review', 'findings', 'patch', 'summaryMarkdown',
  'ciWarningDispositionsSha256',
]);
const SAFE_RULE = /^[a-z][a-z0-9-]{2,63}$/;
const CATEGORIES = new Set([
  'cpp-lifetime', 'memory-safety', 'com-authorization', 'command-path',
  'session-routing', 'agent-input', 'confirmation', 'secret-handling',
  'filesystem', 'packaging', 'workflow-security', 'dependency-security',
]);
const CHECKS = new Set([
  'deterministic-scope', 'codeql-cpp', 'codeql-rust', 'cargo-audit',
  'cpp-audit-mode', 'native-windows', 'wta-tests', 'manual-review',
]);
const SECRET_PATTERNS = [
  /-----BEGIN (?:RSA |EC |OPENSSH )?PRIVATE KEY-----/i,
  /\bgh[pousr]_[A-Za-z0-9_]{20,}\b/,
  /\bgithub_pat_[A-Za-z0-9_]{20,}\b/,
  /\b(?:token|secret|password|authorization)["']?\s*[:=]\s*["']?[A-Za-z0-9+/_.=-]{16,}/i,
  /\bbearer[ \t]+[A-Za-z0-9+/_.~=-]{16,}/i,
  /\b(?:session[_-]?capability|capability|mcp[_-]?token|session[_-]?token)["']?\s*[:=]\s*["']?[A-Za-z0-9+/_.~=-]{16,}/i,
];

function fail(message) {
  throw new Error(message);
}

export { text as validatePublicReportText };
function text(value, name, max = 600) {
  if (typeof value !== 'string' || value.trim().length === 0 || value.length > max) {
    fail(`${name} must be a non-empty string of at most ${max} characters; received ${typeof value === 'string' ? value.length : 'non-string'} characters`);
  }
  if (/[\u0000-\u0008\u000b\u000c\u000e-\u001f]/.test(value)) {
    fail(`${name} contains a control character`);
  }
  if (SECRET_PATTERNS.some(pattern => pattern.test(value))) {
    fail(`${name} appears to contain secret material`);
  }
  return value.trim();
}

export function normalizePath(value, name = 'path') {
  if (typeof value !== 'string' || value.length === 0 || value.length > 300) {
    fail(`${name} is invalid`);
  }
  if (value.includes('\\') || value.startsWith('/') || /^[A-Za-z]:/.test(value) ||
      value.split('/').some(part => part === '' || part === '.' || part === '..') ||
      /[\u0000-\u001f]/.test(value)) {
    fail(`${name} must be a normalized repository-relative path`);
  }
  return value;
}

export function validateRepairTargetPath(value) {
  const path = normalizePath(value, 'repair target path');
  if (!/^tools\/wta\/src\/.*\.rs$/.test(path)) {
    fail('repair target is outside the automatic-fix allowlist');
  }
  const parts = path.split('/');
  const name = parts.pop();
  // Naming exclusions are conservative; inline cfg/module ownership remains a source-review obligation.
  if (/^(?:tests?\.rs|.*_tests?\.rs|test_support\.rs)$/i.test(name) ||
      parts.some(part => /^(?:tests?|test_support)$/i.test(part))) {
    fail('test-only repair target paths remain blocked for guidance');
  }
  return path;
}

export function classifyPath(path) {
  const domains = new Set();
  if (/^src\//.test(path)) {
    domains.add('product-source');
  }
  if (/^test\//.test(path)) {
    domains.add('product-tests');
  }
  if (/^tools\/wta\//.test(path)) {
    domains.add('wta');
  }
  if (/^(?:tools|installer|\.cargo)\//.test(path)) domains.add('build-tooling');
  if (/^src\/.*\.(?:cpp|c|h|hpp|idl)$/.test(path)) {
    domains.add('cpp-memory');
  }
  if (/^src\/cascadia\/(?:TerminalProtocol|WindowsTerminal|TerminalApp)\//.test(path) ||
      /^src\/tools\/wtcli\//.test(path)) {
    domains.add('com-protocol');
  }
  if (/^tools\/wta\/.*\.rs$/.test(path)) {
    domains.add('wta-rust');
  }
  if (/^tools\/wta\/src\/(?:master|helper|protocol|agent_tools)\//.test(path)) {
    domains.add('session-routing');
  }
  if (/(?:hook|agent_event|osc)/i.test(path)) {
    domains.add('hooks-untrusted-input');
  }
  if (path === 'AGENTS.md' || /^(?:\.agents|\.github)\//.test(path)) {
    domains.add('workflow-credentials');
  }
  if (/^(?:src\/cascadia\/CascadiaPackage\/|build\/|installer\/|tools\/wta\/.*(?:runtime_paths|logging))/.test(path)) {
    domains.add('packaging-paths-diagnostics');
  }
  if (/^(?:tools\/wta\/Cargo\.(?:toml|lock)|installer\/bootstrap\/Cargo\.(?:toml|lock)|NOTICE\.md|tools\/wta\/cgmanifest\.json)$/.test(path)) {
    domains.add('dependency-supply-chain');
  }
  if (path === 'doc/security-model.md') {
    domains.add('security-model');
  }
  return [...domains].sort();
}

function capturedCommand(command, args, options) {
  try {
    return execFileSync(command, args, { ...options, stdio: ['pipe', 'pipe', 'pipe'] });
  } catch (cause) {
    throw new Error('security-review: native command failed; raw diagnostics withheld', { cause });
  }
}

function git(args, cwd, environment = {}, input) {
  return capturedCommand('git', ['-c', 'core.fsmonitor=false', '-c', 'core.hooksPath=/dev/null', '--no-pager', ...args], {
    encoding: 'utf8',
    maxBuffer: 16 * 1024 * 1024,
    timeout: 30_000,
    ...(input === undefined ? {} : { input }),
    ...(cwd ? { cwd } : {}),
    env: { ...process.env, ...environment, GIT_NO_REPLACE_OBJECTS: '1', GIT_PAGER: 'cat' },
  });
}

function parseNameStatus(raw) {
  const parts = raw.split('\0');
  if (parts.at(-1) === '') parts.pop();
  const files = [];
  for (let index = 0; index < parts.length;) {
    const status = parts[index++];
    if (!/^[ACDMRTUXB][0-9]*$/.test(status)) fail(`unexpected git status ${status}`);
    const oldPath = normalizePath(parts[index++], 'changed path');
    let path = oldPath;
    if (status[0] === 'R' || status[0] === 'C') {
      path = normalizePath(parts[index++], 'renamed path');
    }
    files.push({
      status, path, ...(path === oldPath ? {} : { oldPath }),
      domains: [...new Set([...classifyPath(oldPath), ...classifyPath(path)])].sort(),
    });
  }
  return files;
}

function stableJson(value) {
  if (Array.isArray(value)) return `[${value.map(stableJson).join(',')}]`;
  if (value && typeof value === 'object') {
    return `{${Object.keys(value).sort().map(key => `${JSON.stringify(key)}:${stableJson(value[key])}`).join(',')}}`;
  }
  return JSON.stringify(value);
}

export function buildScope(baseSha, headSha, prNumber, relation, rawNameStatus, observedBaseSha = baseSha, mode = 'guide', immutableHunks = []) {
  if (!SHA.test(baseSha) || !SHA.test(headSha) || !SHA.test(observedBaseSha)) {
    fail('base and head must be lowercase 40-character SHAs');
  }
  if (!Number.isInteger(prNumber) || prNumber < 1) fail('PR number must be positive');
  if (!['same-repo', 'fork'].includes(relation)) fail('repository relation is invalid');
  if (!['repair', 'guide'].includes(mode)) fail('review mode is invalid');
  const changedFiles = parseNameStatus(rawNameStatus);
  const domains = [...new Set(changedFiles.flatMap(file => file.domains))].sort();
  const scope = {
    version: 1,
    prNumber,
    baseSha,
    observedBaseSha,
    headSha,
    repositoryRelation: relation,
    mode,
    applicable: domains.length > 0,
    domains,
    changedFiles,
    immutableHunks,
    reviewReferences: [
      'doc/security-model.md',
      'tools/wta/AGENTS.md',
      'src/cascadia/TerminalProtocol/TerminalProtocol.idl',
      'src/cascadia/WindowsTerminal/TerminalProtocolComServer.cpp',
      'tools/wta/src/master/mod.rs',
      'tools/wta/src/agent_tools/session_mcp.rs',
    ],
    analyzerLimits: {
      codeql: 'Current CodeQL supports C/C++ and Rust, but this workflow does not run PR code or a Windows build; consume separate CodeQL checks only when they match this head SHA.',
      cpp: 'CppCoreCheck/AuditMode and native TAEF validation require the Windows build pipeline.',
      rust: 'cargo audit covers dependency advisories, not WTA source trust-boundary behavior.',
    },
  };
  return { ...scope, scopeSha256: createHash('sha256').update(stableJson(scope)).digest('hex') };
}

export function readImmutableHunks(scope, workspace) {
  if (!SHA.test(scope?.baseSha ?? '') || !SHA.test(scope?.headSha ?? '') ||
      !Array.isArray(scope.changedFiles)) fail('immutable hunk inputs are invalid');
  const treeEntry = (revision, path) => {
    const entry = git(['ls-tree', '-z', revision, '--', path], workspace);
    if (entry === '') return {};
    const match = /^([0-7]{6}) (blob|tree|commit) [0-9a-f]{40}\t([^\0]+)\0$/.exec(entry);
    if (!match || match[3] !== path) fail('immutable tree entry does not match the requested path');
    return { mode: match[1], type: match[2] };
  };
  return scope.changedFiles.map(file => {
    const path = normalizePath(file.path);
    const baseEntry = treeEntry(scope.baseSha, normalizePath(file.oldPath ?? path));
    const headEntry = treeEntry(scope.headSha, path);
    const blob = headEntry.type === 'blob'
      ? git(['cat-file', 'blob', `${scope.headSha}:${path}`], workspace) : '';
    const headLineCount = blob.length === 0 ? 0 : blob.split('\n').length - (blob.endsWith('\n') ? 1 : 0);
    const diff = readSecurityDiff(scope, file.oldPath ? [file.oldPath, path] : [path], workspace);
    const hunks = [];
    let baseLine = 0;
    let headLine = 0;
    let active = false;
    let change;
    const flush = () => {
      if (change) hunks.push(change);
      change = undefined;
    };
    for (const line of diff.split('\n')) {
      const header = /^@@ -(\d+)(?:,(\d+))? \+(\d+)(?:,(\d+))? @@/.exec(line);
      if (header) {
        flush();
        baseLine = Number(header[1]) + (header[2] === '0' ? 1 : 0);
        headLine = Number(header[3]) + (header[4] === '0' ? 1 : 0);
        active = true;
      } else if (line.startsWith('diff --git ')) {
        flush();
        active = false;
      } else if (active && (line.startsWith('-') || line.startsWith('+'))) {
        change ??= { baseStart: baseLine, baseCount: 0, headStart: headLine, headCount: 0 };
        if (line[0] === '-') { change.baseCount++; baseLine++; }
        else { change.headCount++; headLine++; }
      } else if (active && line.startsWith(' ')) {
        flush();
        baseLine++;
        headLine++;
      }
    }
    flush();
    return { path, headLineCount, hunks, baseMode: baseEntry.mode ?? null, baseType: baseEntry.type ?? null,
      headMode: headEntry.mode ?? null, headType: headEntry.type ?? null };
  });
}

function validateRepairAnchors(report, metadata) {
  // Hunk membership limits repair eligibility; it does not prove regression causality or vulnerability semantics.
  const repairs = report.findings?.filter(finding => finding.fixDisposition?.state === 'proposed');
  if (!repairs?.length) fail('repair anchors require proposed findings');
  for (const finding of repairs) {
    const file = metadata?.find(item => item.path === finding.file);
    if (!file || !Number.isSafeInteger(file.headLineCount) || file.headLineCount < 1 ||
        !Number.isSafeInteger(finding.startLine) || !Number.isSafeInteger(finding.endLine) ||
        finding.startLine < 1 || finding.endLine < finding.startLine || finding.endLine > file.headLineCount ||
        !Array.isArray(file.hunks) || !file.hunks.some(hunk => {
          if (!['baseStart', 'baseCount', 'headStart', 'headCount'].every(key =>
            Number.isSafeInteger(hunk[key]) && hunk[key] >= 0) ||
              hunk.baseCount + hunk.headCount === 0 || hunk.headStart < 1) return false;
          // A deletion maps to surviving HEAD context, including the preceding line at EOF.
          const start = hunk.headCount === 0 ? Math.min(hunk.headStart, file.headLineCount) : hunk.headStart;
          const end = hunk.headCount === 0 ? start : start + hunk.headCount - 1;
          return end <= file.headLineCount && finding.startLine <= end && finding.endLine >= start;
        })) {
      fail('automatic repair finding must overlap an immutable HEAD diff hunk within source EOF');
    }
  }
}

function findingId(finding) {
  const anchor = `${finding.rule}\0${finding.category}\0${finding.file}\0${finding.startLine}`;
  return `ITSEC-${createHash('sha256').update(anchor).digest('hex').slice(0, 12).toUpperCase()}`;
}

export function createReportTemplate(scope) {
  if (!scope || scope.version !== 1 || !SHA.test(scope.baseSha) || !SHA.test(scope.headSha) ||
      !/^[0-9a-f]{64}$/.test(scope.scopeSha256 ?? '') ||
      !Number.isInteger(scope.prNumber) || scope.prNumber < 1 ||
      !['same-repo', 'fork'].includes(scope.repositoryRelation) ||
      !['guide', 'repair'].includes(scope.mode)) {
    fail('report template requires a valid immutable scope');
  }
  return {
    version: 1,
    prNumber: scope.prNumber,
    baseSha: scope.baseSha,
    headSha: scope.headSha,
    scopeSha256: scope.scopeSha256,
    repositoryRelation: scope.repositoryRelation,
    mode: scope.mode,
    summary: '',
    checks: [
      {
        name: 'deterministic-scope',
        status: 'pass',
        headSha: scope.headSha,
        evidence: 'Immutable diff classified by the trusted scope validator.',
      },
    ],
    review: { status: 'not-required', reviewer: 'none', evidence: 'No automatic repair was attempted.' },
    findings: [],
    patch: [],
  };
}

export function validateReport(report, scope, phase = 'final') {
  if (!['candidate', 'proposal', 'final'].includes(phase)) fail('unknown report validation phase');
  if (phase === 'candidate' && (scope.mode !== 'repair' || scope.repositoryRelation !== 'same-repo')) {
    fail('candidate validation is available only for same-repository repair submission');
  }
  if (!report || typeof report !== 'object' || Array.isArray(report)) {
    fail('report envelope is invalid');
  }
  if (Reflect.ownKeys(report).some(key => !REPORT_KEYS.has(key))) {
    fail('report envelope contains unsupported fields');
  }
  if ([...REPORT_KEYS].some(key => !['summaryMarkdown', 'ciWarningDispositionsSha256'].includes(key) &&
      !Object.hasOwn(report, key)) || report.version !== 1) {
    fail('report envelope is invalid');
  }
  for (const key of ['baseSha', 'headSha']) {
    if (report[key] !== scope[key]) fail(`report ${key} does not match immutable scope`);
  }
  if (report.prNumber !== scope.prNumber || report.scopeSha256 !== scope.scopeSha256 ||
      report.repositoryRelation !== scope.repositoryRelation || report.mode !== scope.mode) {
    fail('report identity does not match immutable scope');
  }
  const summary = text(report.summary, 'summary', 800);
  if (!Array.isArray(report.checks) || report.checks.length < 1 || report.checks.length > 12) {
    fail('checks must contain 1 to 12 entries');
  }
  const checks = report.checks.map((check, index) => {
    if (!check || typeof check !== 'object' || !CHECKS.has(check.name) ||
        !['pass', 'fail', 'skipped', 'blocked'].includes(check.status)) {
      fail(`check ${index + 1} is invalid`);
    }
    if (check.status === 'pass' && check.headSha !== scope.headSha) {
      fail(`passing check ${check.name} must identify the immutable head SHA`);
    }
    if (check.name !== 'deterministic-scope' && check.status === 'pass') {
      fail(`passing check ${check.name} cannot claim build or test validation in this source-review workflow`);
    }
    return {
      name: check.name,
      status: check.status,
      evidence: text(check.evidence, `check ${index + 1} evidence`, 500),
      ...(check.status === 'pass' ? { headSha: check.headSha } : {}),
    };
  });
  if (!checks.some(check => check.name === 'deterministic-scope' && check.status === 'pass')) {
    fail('deterministic-scope PASS is required');
  }
  const reviewStatuses = phase === 'candidate'
    ? ['pending', 'not-required', 'fail']
    : ['source-pass', 'not-required', 'fail'];
  if (!report.review || !reviewStatuses.includes(report.review.status)) {
    fail('independent review result is invalid');
  }
  const review = {
    status: report.review.status,
    reviewer: text(report.review.reviewer, 'independent reviewer', 100),
    evidence: text(report.review.evidence, 'independent review evidence', 500),
    ...(report.review.status === 'source-pass' ? {
      headSha: report.review.headSha,
      patchSha256: report.review.patchSha256,
    } : {}),
  };
  if (review.status === 'source-pass' &&
      (review.headSha !== scope.headSha || !/^[0-9a-f]{64}$/.test(review.patchSha256 ?? ''))) {
    fail('independent SOURCE_PASS must bind the immutable head and final patch digest');
  }
  if (!Array.isArray(report.findings) || report.findings.length > 20) {
    fail('findings must be an array with at most 20 entries');
  }
  const changed = new Set(scope.changedFiles.flatMap(file => file.oldPath ? [file.oldPath, file.path] : [file.path]));
  const findings = report.findings.map((finding, index) => {
    if (!finding || typeof finding !== 'object' || !SAFE_RULE.test(finding.rule) ||
        !['high', 'medium', 'low'].includes(finding.severity) ||
        !['high', 'medium', 'low'].includes(finding.confidence) ||
        !CATEGORIES.has(finding.category)) {
      fail(`finding ${index + 1} has invalid classification`);
    }
    const file = normalizePath(finding.file, `finding ${index + 1} file`);
    if (!changed.has(file)) fail(`finding ${index + 1} is not anchored in a changed file`);
    if (!Number.isInteger(finding.startLine) || finding.startLine < 1 ||
        !Number.isInteger(finding.endLine) || finding.endLine < finding.startLine) {
      fail(`finding ${index + 1} has invalid lines`);
    }
    if (!Array.isArray(finding.evidence) || finding.evidence.length < 1 || finding.evidence.length > 6) {
      fail(`finding ${index + 1} evidence is invalid`);
    }
    const evidence = finding.evidence.map((item, evidenceIndex) => {
      if (!item || typeof item !== 'object' ||
          !['verified-reproducer', 'source-trace', 'analyzer', 'hypothesis'].includes(item.kind)) {
        fail(`finding ${index + 1} evidence ${evidenceIndex + 1} is invalid`);
      }
      return {
        kind: item.kind,
        reference: text(item.reference, `finding ${index + 1} evidence reference`, 300),
        detail: text(item.detail, `finding ${index + 1} evidence detail`, 500),
      };
    });
    if (finding.severity === 'high' && finding.confidence === 'high' &&
        evidence.every(item => item.kind === 'hypothesis')) {
      fail(`finding ${index + 1} cannot claim high-confidence HIGH from hypothesis-only evidence`);
    }
    const disposition = finding.fixDisposition?.state;
    const allowedDisposition = finding.severity === 'high'
      ? (scope.mode === 'repair'
        ? ['blocked', 'proposed']
        : ['blocked'])
      : ['advice-only'];
    if (!allowedDisposition.includes(disposition)) {
      fail(`finding ${index + 1} has an invalid fix disposition`);
    }
    if (disposition === 'proposed') {
      if (finding.confidence !== 'high' || evidence.every(item => item.kind === 'hypothesis')) {
        fail(`finding ${index + 1} proposed disposition requires high confidence and strong evidence`);
      }
      if (review.status !== (phase === 'candidate' ? 'pending' : 'source-pass') ||
          review.reviewer !== 'security-repair-verifier') {
        fail(`finding ${index + 1} proposed disposition requires the independent security review gate`);
      }
    }
    return {
      id: findingId(finding),
      rule: finding.rule,
      severity: finding.severity,
      confidence: finding.confidence,
      category: finding.category,
      file,
      startLine: finding.startLine,
      endLine: finding.endLine,
      observed: text(finding.observed, `finding ${index + 1} observed`),
      expected: text(finding.expected, `finding ${index + 1} expected`),
      impact: text(finding.impact, `finding ${index + 1} impact`),
      evidence,
      proposedFix: text(finding.proposedFix, `finding ${index + 1} proposedFix`),
      validation: text(finding.validation, `finding ${index + 1} validation`),
      fixDisposition: {
        state: disposition,
        reason: text(finding.fixDisposition.reason, `finding ${index + 1} disposition reason`, 500),
      },
    };
  });
  if (!Array.isArray(report.patch) || report.patch.length > 20) {
    fail('patch must be an array with at most 20 entries');
  }
  const patch = report.patch.map((item, index) => {
    if (!item || typeof item !== 'object') fail(`patch item ${index + 1} is invalid`);
    const path = validateRepairTargetPath(item.path);
    return { path, summary: text(item.summary, `patch item ${index + 1} summary`, 300) };
  });
  const repairs = findings.filter(finding => finding.fixDisposition.state === 'proposed');
  if (repairs.length > 0) {
    validateRepairScope(scope);
    const { scopeSha256, ...identity } = scope;
    if (createHash('sha256').update(stableJson(identity)).digest('hex') !== scopeSha256) {
      fail('immutable hunk scope identity does not match its hash');
    }
    validateRepairAnchors({ findings: repairs }, scope.immutableHunks);
  }
  if (phase === 'candidate' && ((review.status === 'pending') !== (patch.length > 0))) {
    fail('pending independent review requires a patched repair candidate');
  }
  if (scope.mode === 'guide' && patch.length !== 0) fail('guide mode cannot contain a patch');
  if ((repairs.length === 0) !== (patch.length === 0)) {
    fail('proposed findings and patch entries must either both be present or both be absent');
  }
  const patchPaths = new Set(patch.map(item => item.path));
  for (const finding of repairs) {
    if (!patchPaths.has(finding.file)) fail(`proposed finding ${finding.id} has no patch entry for its source file`);
  }
  const repairPaths = new Set(repairs.map(finding => finding.file));
  for (const item of patch) {
    if (!repairPaths.has(item.path)) fail(`patch path ${item.path} has no proposed finding`);
  }
  if (report.summaryMarkdown !== undefined) text(report.summaryMarkdown, 'agent-authored summary Markdown', 10 * 1024);
  if (report.ciWarningDispositionsSha256 !== undefined &&
      !/^[0-9a-f]{64}$/.test(report.ciWarningDispositionsSha256)) fail('invalid CI warning proposal digest');
  return {
    version: report.version,
    prNumber: report.prNumber,
    baseSha: report.baseSha,
    headSha: report.headSha,
    scopeSha256: report.scopeSha256,
    repositoryRelation: report.repositoryRelation,
    mode: report.mode,
    summary, checks, review, findings, patch,
    ...(report.summaryMarkdown === undefined ? {} : { summaryMarkdown: report.summaryMarkdown }),
    ...(report.ciWarningDispositionsSha256 === undefined ? {} : {
      ciWarningDispositionsSha256: report.ciWarningDispositionsSha256,
    }),
  };
}

export function validateProposal(report, scope) {
  if (scope.mode !== 'repair' || scope.repositoryRelation !== 'same-repo') {
    fail('repair proposals require same-repository repair scope');
  }
  if (report.checks?.some(check => check.name !== 'deterministic-scope' && check.status === 'pass')) {
    fail('agent proposal cannot claim passing final-patch validation');
  }
  const validated = validateReport(report, scope, 'proposal');
  if (validated.patch.length > 0) validateRepairScope(scope);
  return validated;
}

export function validateCandidate(report, scope) {
  if (scope.mode !== 'repair' || scope.repositoryRelation !== 'same-repo') {
    fail('repair candidates require same-repository repair scope');
  }
  if (report.checks?.some(check => check.name !== 'deterministic-scope' && check.status === 'pass')) {
    fail('agent candidate cannot claim passing final-patch validation');
  }
  const validated = validateReport(report, scope, 'candidate');
  if (validated.patch.length > 0) validateRepairScope(scope);
  return validated;
}

export function submitSecurityReport(json, scope, outputPath, summaryMarkdown) {
  if (typeof json !== 'string' || Buffer.byteLength(json, 'utf8') > 10 * 1024) {
    fail('report input must be JSON text of at most 10 KiB');
  }
  const input = JSON.parse(json);
  if (Object.hasOwn(input, 'ciWarningDispositionsSha256')) fail('model submission cannot claim trusted CI warning completion');
  input.summaryMarkdown = summaryMarkdown ?? input.summaryMarkdown;
  if (input?.review?.status === 'source-pass') {
    fail('model submission cannot claim trusted independent SOURCE_PASS');
  }
  const report = scope.mode === 'repair' ? validateCandidate(input, scope) : validateReport(input, scope);
  validateSummaryMarkdown(report);
  const serialized = serializeSecurityReport(report);
  const path = resolve(outputPath);
  const stat = lstatSync(path);
  if (!stat.isFile() || stat.isSymbolicLink() || realpathSync(path) !== path) {
    fail('native report destination must remain a regular file without symlink ancestors');
  }
  const platformFlags = process.platform === 'win32' ? constants.O_CREAT : constants.O_NOFOLLOW;
  const fd = openSync(path, constants.O_WRONLY | constants.O_TRUNC | platformFlags);
  try {
    writeFileSync(fd, serialized);
  } finally {
    closeSync(fd);
  }
  return { accepted: true, mode: report.mode, findings: report.findings.length, patchEntries: report.patch.length };
}

export function serializeSecurityReport(report) {
  const serialized = `${JSON.stringify(report, null, 2)}\n`;
  if (Buffer.byteLength(serialized, 'utf8') > SECURITY_REPORT_MAX_BYTES) {
    fail('serialized security report exceeds the 64 KiB native output limit');
  }
  return serialized;
}

export function readSecurityDiff(scope, paths = [], workspace) {
  if (!SHA.test(scope?.baseSha ?? '') || !SHA.test(scope?.headSha ?? '') ||
      !Array.isArray(paths) || paths.length > 20) fail('immutable diff inputs are invalid');
  const selected = paths.map(path => normalizePath(path));
  return git(['--no-pager', 'diff', '--no-ext-diff', '--no-textconv', '--find-renames', '--unified=20',
    scope.baseSha, scope.headSha, '--', ...selected], workspace);
}

// Version 1 offsets count UTF-16 code units, not lines or UTF-8 bytes.
// Bound the serialized native receipt as well as the text, including escaped
// control characters. Never split a surrogate pair at a page boundary.
export function securityDiffPage(scope, diff, offset = 0) {
  if (!SHA.test(scope?.baseSha ?? '') || !SHA.test(scope?.headSha ?? '') ||
      typeof diff !== 'string' || !Number.isSafeInteger(offset) || offset < 0 ||
      offset > diff.length || (diff.length > 0 && offset === diff.length) ||
      (offset > 0 && /[\uD800-\uDBFF]/.test(diff[offset - 1]) && /[\uDC00-\uDFFF]/.test(diff[offset]))) {
    fail('immutable diff page offset or identity is invalid');
  }
  let end = Math.min(diff.length, offset + 4096);
  const receipt = () => ({
    version: 1, baseSha: scope.baseSha, headSha: scope.headSha,
    offset, totalLength: diff.length, nextOffset: end < diff.length ? end : null,
    diff: diff.slice(offset, end),
  });
  for (;;) {
    if (end < diff.length && /[\uD800-\uDBFF]/.test(diff[end - 1]) && /[\uDC00-\uDFFF]/.test(diff[end])) end--;
    const page = receipt();
    if (Buffer.byteLength(JSON.stringify(page), 'utf8') <= 8192) return page;
    end = offset + Math.floor((end - offset) / 2);
  }
}

export function readSecurityDiffPage(scope, paths = [], offset = 0, workspace) {
  return securityDiffPage(scope, readSecurityDiff(scope, paths, workspace), offset);
}

export function readSecuritySource(scope, revision, path, startLine = 1, endLine = 400, workspace) {
  const sha = revision === 'base' ? scope?.baseSha : revision === 'head' ? scope?.headSha : '';
  if (!SHA.test(sha ?? '') || !Number.isSafeInteger(startLine) || startLine < 1 ||
      !Number.isSafeInteger(endLine) || endLine < startLine || endLine - startLine >= 800) {
    fail('source read needs immutable base/head and a range of at most 800 lines');
  }
  const content = git(['cat-file', 'blob', `${sha}:${normalizePath(path)}`], workspace);
  const lines = content.length === 0 ? [] : content.split('\n');
  if (content.endsWith('\n')) lines.pop();
  if (startLine > lines.length) fail('source read starts beyond immutable blob EOF');
  return lines.slice(startLine - 1, endLine)
    .map((line, index) => `${startLine + index}: ${line}`).join('\n');
}

export function inspectSecurityRepair(scope, workspace) {
  if (scope?.mode !== 'repair' || !SHA.test(scope.headSha ?? '')) fail('repair inspection is not available in guide mode');
  // Setup restores trusted guidance without moving HEAD or the original index.
  const patch = git(['--no-pager', 'diff', '--no-ext-diff', '--no-textconv', '--binary', '--full-index', scope.headSha, '--',
    '.', ...TRUSTED_GUIDANCE_ROOTS.map(path => `:(top,exclude,literal)${path}`)], workspace);
  validateRepairChanges(scope, patch);
  return { patch, patchSha256: createHash('sha256').update(patch).digest('hex'), headSha: scope.headSha };
}

export function validateRepairChanges(scope, patch) {
  const { scopeSha256, ...identity } = scope;
  if (scopeSha256 !== createHash('sha256').update(stableJson(identity)).digest('hex')) {
    fail('immutable hunk scope identity does not match its hash');
  }
  if (patch !== '') validateRepairScope(scope);
  let file;
  let oldLine = 0;
  let oldRemaining = 0;
  let newRemaining = 0;
  let segment;
  let changedSegments = 0;
  const flush = () => {
    if (!segment) return;
    const ranges = file?.hunks?.map(hunk => ({
      start: hunk.headCount ? hunk.headStart : Math.min(hunk.headStart, file.headLineCount),
      end: hunk.headCount ? hunk.headStart + hunk.headCount - 1 : Math.min(hunk.headStart, file.headLineCount),
    })) ?? [];
    const authorized = line => ranges.some(range => range.start >= 1 && line >= range.start && line <= range.end);
    const permitted = file && (segment.removed
      ? Array.from({ length: segment.removed }, (_, i) => segment.start + i).every(authorized)
      : ranges.some(range => range.start >= 1 && segment.start - 1 >= range.start - 1 && segment.start - 1 <= range.end));
    if (!permitted) {
      fail('actual repair changes extend outside authorized immutable HEAD hunks; manual repair required');
    }
    changedSegments++;
    segment = undefined;
  };
  const complete = () => {
    flush();
    if (oldRemaining || newRemaining) fail('repair patch hunk counts are invalid');
  };
  for (const line of patch.split('\n')) {
    if (line.startsWith('diff --git ')) {
      complete();
      file = undefined;
    } else if (line.startsWith('+++ b/') && !oldRemaining && !newRemaining) {
      const path = validateRepairTargetPath(line.slice(6));
      file = scope.immutableHunks?.find(item => item.path === path);
      if (!file || !scope.changedFiles.some(item => item.path === path && item.status === 'M')) {
        fail('repair patch path is outside immutable scope');
      }
    } else if (line.startsWith('@@ ')) {
      complete();
      const header = /^@@ -(\d+)(?:,(\d+))? \+(\d+)(?:,(\d+))? @@/.exec(line);
      if (!header || !file) fail('repair patch hunk is invalid');
      oldRemaining = Number(header[2] ?? 1);
      newRemaining = Number(header[4] ?? 1);
      oldLine = Number(header[1]) + (oldRemaining === 0 ? 1 : 0);
      if (oldLine < 1 || oldLine + oldRemaining - 1 > file.headLineCount) fail('repair patch exceeds immutable HEAD EOF');
    } else if (oldRemaining || newRemaining) {
      if (line.startsWith('\\ No newline')) continue;
      if (line[0] === ' ') { flush(); oldLine++; oldRemaining--; newRemaining--; }
      else if (line[0] === '-') {
        segment ??= { start: oldLine, removed: 0 };
        segment.removed++; oldLine++; oldRemaining--;
      } else if (line[0] === '+') {
        segment ??= { start: oldLine, removed: 0 };
        newRemaining--;
      } else fail('repair patch contains an invalid hunk line');
      if (oldRemaining < 0 || newRemaining < 0) fail('repair patch hunk counts are invalid');
    } else if (/^(GIT binary patch|Binary files|new file mode|deleted file mode|old mode|new mode|rename |copy )/.test(line)) {
      fail('repair patch changes file type, mode, or status');
    }
  }
  complete();
  if (patch !== '' && changedSegments === 0) fail('nonempty repair patch requires actual change hunks');
}

function prospectiveRepairPatch(scope, root, entries) {
  const directory = mkdtempSync(resolve(root, '.security-repair-index-'));
  const env = { ...process.env, GIT_NO_REPLACE_OBJECTS: '1', GIT_PAGER: 'cat', GIT_INDEX_FILE: resolve(directory, 'index') };
  const run = (args, input) => capturedCommand('git', ['-c', 'core.fsmonitor=false', '-c', 'core.hooksPath=/dev/null', '--no-pager', ...args], {
    cwd: root, env, input, encoding: 'utf8', timeout: 30_000, maxBuffer: 16 * 1024 * 1024,
  });
  try {
    run(['read-tree', scope.headSha]);
    for (const [path, content] of entries) {
      const blob = run(['hash-object', '-w', '--stdin'], content).trim();
      run(['update-index', '--add', '--cacheinfo', `100644,${blob},${path}`]);
    }
    const patch = run(['diff', '--cached', '--no-ext-diff', '--no-textconv', '--unified=0',
      '--inter-hunk-context=0', scope.headSha, '--']);
    validateRepairChanges(scope, patch);
    return patch;
  } finally {
    rmSync(directory, { recursive: true, force: true });
  }
}

function securityRepairTarget(scope, workspace, path) {
  if (scope?.repositoryRelation !== 'same-repo') fail('repair writer requires same-repository scope');
  validateRepairScope(scope);
  const relative = normalizePath(path);
  if (!scope.changedFiles.some(file => file.status === 'M' && file.path === relative) ||
      !/^tools\/wta\/src\/.*\.rs$/.test(relative)) {
    fail('repair writer accepts only existing modified WTA Rust source in the immutable scope');
  }
  validateRepairTargetPath(relative);
  const root = realpathSync(resolve(workspace));
  const target = resolve(root, relative);
  if (!target.startsWith(`${root}${sep}`) || realpathSync(target) !== target ||
      !lstatSync(target).isFile() || lstatSync(target).isSymbolicLink()) {
    fail('repair target must be a regular file without symlink ancestors');
  }
  const entry = git(['ls-tree', scope.headSha, '--', relative], root).trim();
  if (!/^100644 blob [0-9a-f]{40}\t/.test(entry)) fail('repair target must be an immutable non-executable Git blob');
  return { root, target };
}

export function writeSecurityRepair(scope, workspace, path, content) {
  const { root, target } = securityRepairTarget(scope, workspace, path);
  if (typeof content !== 'string' || Buffer.byteLength(content, 'utf8') > 512 * 1024 ||
      content.includes('\0')) fail('repair source must be text of at most 512 KiB without NUL');
  inspectSecurityRepair(scope, root);
  prospectiveRepairPatch(scope, root, [[normalizePath(path), content]]);
  const platformFlags = process.platform === 'win32' ? constants.O_CREAT : constants.O_NOFOLLOW;
  const fd = openSync(target, constants.O_WRONLY | constants.O_TRUNC | platformFlags);
  try {
    writeFileSync(fd, content);
  } finally {
    closeSync(fd);
  }
  return inspectSecurityRepair(scope, root);
}

export function replaceSecurityRepairText(scope, workspace, path, editsJson) {
  const { target } = securityRepairTarget(scope, workspace, path);
  if (typeof editsJson !== 'string' || Buffer.byteLength(editsJson, 'utf8') > 8192) {
    fail('repair edits must be JSON text of at most 8 KiB');
  }
  const edits = JSON.parse(editsJson);
  if (!Array.isArray(edits) || edits.length < 1 || edits.length > 8) {
    fail('repair requires 1 to 8 exact text replacements');
  }
  const bytes = readFileSync(target);
  let content = bytes.toString('utf8');
  if (!Buffer.from(content, 'utf8').equals(bytes)) fail('repair target must contain valid UTF-8 source');
  for (const edit of edits) {
    if (!edit || typeof edit.oldText !== 'string' || edit.oldText.length === 0 ||
        typeof edit.newText !== 'string' || edit.oldText.includes('\0') || edit.newText.includes('\0')) {
      fail('each repair edit requires nonempty oldText and NUL-free source text');
    }
    if (content.split(edit.oldText).length !== 2) fail('repair oldText must match exactly once');
    content = content.replace(edit.oldText, () => edit.newText);
  }
  return writeSecurityRepair(scope, workspace, path, content);
}

export function verifyCredentialFree(workspace) {
  const query = pattern => {
    const result = spawnSync('git', [
      '-c', 'core.fsmonitor=false', 'config', '--get-regexp', pattern,
    ], { cwd: workspace, encoding: 'utf8', timeout: 30_000, stdio: ['ignore', 'pipe', 'pipe'] });
    if (result.error || ![0, 1].includes(result.status)) fail('could not verify Git credential postcondition');
    return result.status === 0 ? result.stdout : '';
  };
  if (query('^(credential(\\..*)?\\.helper|http(\\..*)?\\.extraheader)$')) {
    fail('Git credential helper or authentication header remains after cleanup');
  }
  if (/https?:\/\/[^/\s]*@/i.test(query('^remote\\..*\\.url$'))) {
    fail('authenticated Git remote remains after cleanup');
  }
  return true;
}

export function validatePatch(report, actualPaths, patchText = '', scope) {
  if (!Array.isArray(report?.patch) || !Array.isArray(actualPaths) || typeof patchText !== 'string') {
    fail('repair patch inputs are invalid');
  }
  if (report.patch.length > 0 || actualPaths.length > 0 || patchText !== '') {
    if (!scope || typeof scope !== 'object' || Array.isArray(scope) ||
        !Array.isArray(scope.immutableHunks) || !Array.isArray(scope.changedFiles) ||
        !/^[0-9a-f]{64}$/.test(scope.scopeSha256 ?? '')) {
      fail('nonempty repair patch requires authoritative immutable scope');
    }
    validateRepairChanges(scope, patchText);
    for (const key of ['prNumber', 'baseSha', 'headSha', 'scopeSha256', 'repositoryRelation', 'mode']) {
      if (report[key] !== scope[key]) fail('repair patch report identity does not match authoritative immutable scope');
    }
    if (patchText === '') fail('reported repair requires a nonempty actual patch');
  }
  const expected = [...new Set(report.patch.map(item => validateRepairTargetPath(item.path)))].sort();
  const actual = [...new Set(actualPaths.map(path => validateRepairTargetPath(path)))].sort();
  if (JSON.stringify(expected) !== JSON.stringify(actual)) {
    fail(`reported patch paths do not match the working tree: expected [${expected}], actual [${actual}]`);
  }
  if (report.patch.length > 0) {
    const actualDigest = createHash('sha256').update(patchText).digest('hex');
    if (report.review.patchSha256 !== actualDigest) {
      fail('independent SOURCE_PASS does not match the final patch digest');
    }
  }
}

export function validateQueuedOutput(report, queuedOutput) {
  if (!queuedOutput || typeof queuedOutput !== 'object' || !Array.isArray(queuedOutput.items) ||
      (queuedOutput.errors !== undefined && !Array.isArray(queuedOutput.errors))) {
    fail('agent output envelope is invalid');
  }
  if (queuedOutput.errors?.length) fail('agent output ingestion reported errors');
  const types = queuedOutput.items.map(item => item?.type);
  if (types.some(type => typeof type !== 'string')) fail('queued output type is invalid');
  if (types.length !== 1 || types[0] !== 'noop') {
    fail(`${report.mode} analysis worker requires exactly one noop output`);
  }
  const item = queuedOutput.items[0];
  if (Object.getPrototypeOf(item) !== Object.prototype ||
      Reflect.ownKeys(item).length !== 2 || !Object.hasOwn(item, 'type') ||
      !Object.hasOwn(item, 'message') || item.message !== SECURITY_NOOP_MESSAGE) {
    fail('queued noop must contain only the trusted fixed payload');
  }
}

export function stageRepairFiles(report, sourceRoot, targetRoot) {
  if (!report || typeof report !== 'object' || !Array.isArray(report.patch) ||
      report.patch.length < 1 || report.patch.length > 20) {
    fail('repair staging requires 1 to 20 reported patch entries');
  }
  const sourceBase = realpathSync(resolve(sourceRoot));
  const targetBase = realpathSync(resolve(targetRoot));
  const seen = new Set();
  let trusted;
  const copies = [];
  for (const [index, item] of report.patch.entries()) {
    const path = normalizePath(item?.path, `patch item ${index + 1} path`);
    if (!/^tools\/wta\/src\/.*\.rs$/.test(path) || seen.has(path)) {
      fail(`patch item ${index + 1} is not a unique WTA Rust source path`);
    }
    validateRepairTargetPath(path);
    seen.add(path);
    const source = resolve(sourceBase, path);
    const target = resolve(targetBase, path);
    if (!source.startsWith(`${sourceBase}${sep}`) || !target.startsWith(`${targetBase}${sep}`)) {
      fail(`patch item ${index + 1} escapes its workspace`);
    }
    if (realpathSync(source) !== source || realpathSync(target) !== target) {
      fail(`patch item ${index + 1} traverses a symlink or reparse-point ancestor`);
    }
    const sourceStat = lstatSync(source);
    const targetStat = lstatSync(target);
    if (!sourceStat.isFile() || sourceStat.isSymbolicLink() ||
        !targetStat.isFile() || targetStat.isSymbolicLink()) {
      fail(`patch item ${index + 1} must remain a regular tracked file`);
    }
    if ((sourceStat.mode & 0o777) !== (targetStat.mode & 0o777)) {
      fail(`patch item ${index + 1} changes the tracked file mode`);
    }
    const treeEntry = git(['ls-tree', 'HEAD', '--', path], targetBase).trim().split(/\s+/);
    if (treeEntry.length < 3 || treeEntry[0] !== '100644' || treeEntry[1] !== 'blob') {
      fail(`patch item ${index + 1} must target a non-executable regular Git blob`);
    }
    if (!trusted) {
      const head = git(['rev-parse', 'HEAD'], targetBase).trim();
      if (head !== report.headSha) fail('repair staging must use the immutable HEAD');
      const raw = git(['diff', '--no-ext-diff', '--no-textconv', '--name-status', '-z', '--find-renames',
        report.baseSha, report.headSha], targetBase);
      const inputs = buildScope(report.baseSha, report.headSha, report.prNumber,
        report.repositoryRelation, raw, report.baseSha, report.mode);
      trusted = buildScope(report.baseSha, report.headSha, report.prNumber,
        report.repositoryRelation, raw, report.baseSha, report.mode, readImmutableHunks(inputs, targetBase));
      validateRepairScope(trusted);
      validateRepairAnchors(report, trusted.immutableHunks);
    }
    copies.push({ path, target, mode: targetStat.mode & 0o777, bytes: readFileSync(source) });
  }
  prospectiveRepairPatch(trusted, targetBase, copies.map(item => [item.path, item.bytes]));
  for (const item of copies) {
    writeFileSync(item.target, item.bytes);
    chmodSync(item.target, item.mode);
  }
  return [...seen].sort();
}

export function validateRepairScope(scope) {
  if (!scope || scope.mode !== 'repair' || !Array.isArray(scope.changedFiles) ||
      scope.changedFiles.length === 0) {
    fail('automatic repair requires a non-empty trusted repair scope');
  }
  const ineligible = scope.changedFiles
    .map(file => ({
      path: normalizePath(file?.path, 'repair scope path'),
      status: file?.status,
    }))
    .filter(file => file.status !== 'M' || !/^tools\/wta\/src\/.*\.rs$/.test(file.path))
    .map(file => `${file.status ?? 'missing'}:${file.path}`);
  if (ineligible.length > 0) {
    fail(`automatic repair scope contains non-WTA-source paths or non-modification entries: ${ineligible.join(', ')}`);
  }
  if (!Array.isArray(scope.immutableHunks)) fail('automatic repair scope requires immutable regular 100644 base/head blobs');
  for (const file of scope.changedFiles) {
    const entries = scope.immutableHunks.filter(entry => entry?.path === file.path);
    if (entries.length !== 1 || entries[0].baseMode !== '100644' ||
        entries[0].headMode !== '100644' || entries[0].baseType !== 'blob' || entries[0].headType !== 'blob') {
      fail(`automatic repair scope requires immutable regular 100644 base/head blobs: ${file.path}`);
    }
  }
}

export function validateSummaryMarkdown(report) {
  const markdown = report.summaryMarkdown;
  text(markdown, 'agent-authored summary Markdown', 10 * 1024);
  if (Buffer.byteLength(markdown, 'utf8') > 10 * 1024) fail('summary Markdown exceeds 10 KiB');
  const tokens = [...markdown.matchAll(/\{\{commit:([^}]+)\}\}/g)].map(match => match[1]);
  const proposed = report.findings.filter(finding => finding.fixDisposition.state === 'proposed');
  if (tokens.length !== proposed.length || proposed.some((_, index) =>
    tokens.filter(token => token === String(index + 1)).length !== 1)) {
    fail('summary Markdown requires exactly one commit placeholder per proposed finding');
  }
  return markdown;
}

export function publicationDecision(report) {
  const blocking = report.findings.some(finding => finding.severity === 'high' && finding.fixDisposition.state !== 'proposed');
  if (!blocking && report.repositoryRelation === 'same-repo' && report.mode === 'repair' && report.patch.length > 0) return 'push';
  if (report.repositoryRelation === 'fork' && report.mode === 'guide' && report.findings.length > 0) return 'comment';
  return 'none';
}

export const CI_DEFINITION_PATHS = [
  '.github/workflows/pr-ci.yml',
  '.github/workflows/pr-ci-native.yml',
  '.github/workflows/native-accessibility.yml',
  'build/scripts/Run-Tests.ps1',
  'tools/razzle.cmd',
  'tools/.razzlerc.cmd',
  'build/scripts/ci-security-analysis.mjs',
  'build/scripts/Invoke-CiPerformanceAnalysis.ps1',
  '.cargo/config.toml',
  '.cargo/config',
  'src/common.build.pre.props',
  'build/config/codeql-accepted-warnings.json',
  'build/scripts/ci-accessibility-scope.mjs',
  'build/scripts/ci-accessibility-payload.py',
  '.github/scripts/ghaw-pr-architecture-design/architecture-design-review.mjs',
  '.github/scripts/shared/review-snapshot.mjs',
  '.github/scripts/ghaw-pr-localization/verify-localization.ps1',
  '.github/skills/ensure-localization/scripts/localization_checks.ps1',
  'test/accessibility/Invoke-AxeWindowsTestHost.ps1',
  'test/accessibility/Invoke-AxeWindowsScan.ps1',
  'build/scripts/Get-DependenciesFromAppxRecipe.ps1',
];

export function nativeCiReference(run, repository) {
  const matches = run.referenced_workflows?.filter(item =>
    item.path?.split('@')[0] === `${repository}/.github/workflows/pr-ci-native.yml`);
  if (matches?.length !== 1 || !SHA.test(matches[0].sha ?? ''))
    fail('CI has no unambiguous immutable native-workflow provenance');
  return matches[0];
}

export const CI_ORIGIN_JOB = 'native / performance-scope';
export const CI_ORIGIN_STEP = 'Confirm default-target CI origin';

// This is a no-dispatch decision only. It never admits a run to artifact readers.
export async function nativeBuildsSkipped(github, repo, run, trustedSha, jobs) {
  if (!jobs) {
    try {
      jobs = await github.paginate(github.rest.actions.listJobsForWorkflowRun, {
        ...repo, run_id: run.id, per_page: 100,
      });
    } catch {
      console.warn('CI jobs unavailable; falling back to strict native-artifact admission.');
      return false;
    }
  }
  const scope = jobs.filter(job => job.name === CI_ORIGIN_JOB);
  const sameAttempt = job => job.run_id === run.id && job.run_attempt === run.run_attempt &&
    job.status === 'completed';
  const succeeded = name => scope[0].steps?.filter(step =>
    step.name === name && step.status === 'completed' && step.conclusion === 'success').length === 1;
  if (scope.length !== 1 || !sameAttempt(scope[0]) || scope[0].conclusion !== 'success' ||
      !succeeded('Confirm builds not required') || !succeeded(CI_ORIGIN_STEP)) return false;
  for (const name of ['native / C++ build', 'native / C++ unit tests', 'native / Rust build and unit tests']) {
    const matches = jobs.filter(job => job.name === name);
    if (matches.length !== 1 || !sameAttempt(matches[0]) || matches[0].conclusion !== 'skipped')
      fail('Native CI job results do not confirm the scope decision');
  }
  const reference = nativeCiReference(run, `${repo.owner}/${repo.repo}`);
  const commit = (await github.rest.git.getCommit({ ...repo, commit_sha: reference.sha })).data;
  if (commit.sha !== reference.sha || commit.parents?.length !== 2 || commit.parents[1].sha !== run.head_sha)
    fail('Native CI scope revision does not bind the reviewed head');
  if (!SHA.test(trustedSha ?? '')) fail('Missing trusted CI revision');
  const trees = await Promise.all([reference.sha, trustedSha].map(async tree_sha =>
    (await github.rest.git.getTree({ ...repo, tree_sha, recursive: '1' })).data));
  validateCiDefinition(...trees);
  return true;
}

export function validateCiDefinition(sourceTree, comparisonBaseTree) {
  const trees = [sourceTree, comparisonBaseTree];
  for (const tree of trees) {
    if (tree?.truncated !== false || !Array.isArray(tree.tree)) fail('CI implementation requires complete immutable trees');
  }
  const paths = [...new Set([...CI_DEFINITION_PATHS, ...trees.flatMap(tree =>
    tree.tree.filter(file => /(^|\/)\.clang-tidy$/.test(file?.path ?? '')).map(file => file.path))])];
  const definitions = trees.map(tree => {
    return paths.map(path => {
      const entries = tree.tree.filter(file => file?.path === path);
      if (entries.length > 1 || entries.some(file => file.type !== 'blob' ||
          !['100644', '100755'].includes(file.mode) || !SHA.test(file.sha ?? ''))) {
        fail('CI implementation requires immutable regular-file identities');
      }
      return entries.length ? [entries[0].mode, entries[0].type, entries[0].sha] : null;
    });
  });
  for (const path of paths) {
    const index = paths.indexOf(path);
    if (stableJson(definitions[0][index]) !== stableJson(definitions[1][index])) {
      fail('CI implementation differs from the trusted workflow revision; manual review is required');
    }
  }
}

export function validateCiRun(run, identity) {
  const { repository, repositoryId, runId, runAttempt, headSha } = identity;
  if (!SHA.test(headSha ?? '') || !/^[1-9][0-9]*$/.test(String(runId)) ||
      !Number.isSafeInteger(runAttempt) || runAttempt < 1 ||
      !Number.isSafeInteger(repositoryId) || repositoryId < 1 ||
      String(run.id) !== String(runId) || run.run_attempt !== runAttempt ||
      run.repository?.id !== repositoryId || run.repository?.full_name !== repository ||
      run.head_repository?.id !== repositoryId || run.head_repository?.full_name !== repository ||
      run.path !== '.github/workflows/pr-ci.yml' ||
      run.name !== 'PR CI' || run.event !== 'pull_request' ||
      run.head_sha !== headSha || run.status !== 'completed' || run.conclusion !== 'success') {
    fail('CI run identity or successful conclusion is invalid');
  }
}

export function validateCiPull(pull, run, identity) {
  if (pull.state !== 'open' || pull.number !== Number(identity.prNumber) ||
      pull.head?.sha !== identity.headSha || pull.head?.ref !== run.head_branch ||
      pull.head?.repo?.id !== identity.repositoryId || pull.head?.repo?.full_name !== identity.repository ||
      pull.base?.repo?.id !== identity.repositoryId || pull.base?.repo?.full_name !== identity.repository ||
      typeof identity.defaultBranch !== 'string' || !identity.defaultBranch ||
      pull.base?.ref !== identity.defaultBranch ||
      !SHA.test(pull.base?.sha ?? '') || typeof pull.base?.ref !== 'string' ||
      (identity.baseSha !== undefined && pull.base.sha !== identity.baseSha) ||
      (identity.headRef !== undefined && pull.head.ref !== identity.headRef)) {
    fail('stale, foreign or non-default-target CI pull request identity');
  }
}

export function validateCiFreshness(run, runs) {
  if (!Number.isSafeInteger(run.run_number) || run.run_number < 1 || !Array.isArray(runs)) {
    fail('CI freshness requires workflow-scoped run numbers');
  }
  // run_number is monotonic within a workflow; IDs and list order are not clocks.
  if (runs.some(other => other.workflow_id === run.workflow_id &&
      other.path === run.path && other.event === 'pull_request' &&
      other.repository?.id === run.repository.id &&
      other.head_repository?.id === run.head_repository.id &&
      other.head_branch === run.head_branch && other.head_sha === run.head_sha &&
      Number.isSafeInteger(other.run_number) && other.run_number > run.run_number)) {
    fail('A newer PR CI run supersedes this review');
  }
}

export function ciPredatesPullChange(run, pull, timeline) {
  const startsAt = Date.parse(run.created_at);
  if (!Number.isFinite(startsAt) || !Array.isArray(timeline)) fail('CI admission requires PR lifecycle history');
  const pullCreatedAt = typeof pull.created_at === 'string' ? Date.parse(pull.created_at) : NaN;
  if (!Number.isFinite(pullCreatedAt)) fail('CI admission requires a valid PR creation timestamp');
  return startsAt < pullCreatedAt || timeline.some(event => [
    'reopened', 'ready_for_review', 'head_ref_force_pushed', 'base_ref_changed', 'base_ref_force_pushed',
  ].includes(event.event) && Date.parse(event.created_at) > startsAt);
}

export function validateCiArtifact(artifacts, run, name) {
  const matches = artifacts.filter(item => item.name === name);
  if (matches.length !== 1 || matches[0].expired !== false ||
      !Number.isSafeInteger(matches[0].id) || matches[0].id < 1 ||
      matches[0].workflow_run?.id !== run.id ||
      matches[0].workflow_run?.head_sha !== run.head_sha) fail('CI artifact identity is missing, expired or ambiguous');
  return matches[0];
}

export function validateCiArtifacts(artifacts, run) {
  return ['cpp', 'rust'].map(language => {
    const name = `ci-security-${language}-${run.id}-${run.run_attempt}`;
    return { language, id: validateCiArtifact(artifacts, run, name).id, name };
  });
}

export function verifyCiSecurity({ environment = process.env, request, artifactNames, producerJob, requirePublic = false } = {}) {
  const repository = environment.GITHUB_REPOSITORY;
  const identity = {
    repository, repositoryId: Number(environment.GITHUB_REPOSITORY_ID),
    runId: environment.CI_RUN_ID, runAttempt: Number(environment.CI_RUN_ATTEMPT),
    headSha: environment.EXPECTED_HEAD_SHA, prNumber: environment.PR_NUMBER,
    baseSha: environment.EXPECTED_BASE_SHA, headRef: environment.HEAD_REF,
  };
  if (!/^[A-Za-z0-9_.-]+\/[A-Za-z0-9_.-]+$/.test(repository ?? '') ||
      !/^[1-9][0-9]*$/.test(identity.runId ?? '') ||
      !/^[1-9][0-9]*$/.test(environment.CI_RUN_ATTEMPT ?? '') ||
      !/^[1-9][0-9]*$/.test(identity.prNumber ?? '') ||
      !SHA.test(identity.baseSha ?? '') || !identity.headRef ||
      !SHA.test(environment.EXPECTED_WORKFLOW_SHA ?? '')) fail('CI admission inputs are invalid');
  const api = request ?? (endpoint => JSON.parse(capturedCommand('gh', ['api', `/repos/${repository}${endpoint ? `/${endpoint}` : ''}`], {
    encoding: 'utf8', timeout: 30_000, maxBuffer: 16 * 1024 * 1024,
  })));
  const repo = api('');
  if (requirePublic && (repo.visibility !== 'public' || repo.full_name !== repository)) {
    fail('hosted Security review requires a public repository');
  }
  identity.defaultBranch = repo.default_branch;
  const run = api(`actions/runs/${identity.runId}`);
  const collect = (endpoint, key) => {
    const items = [];
    for (let page = 1; page <= 20; page++) {
      const response = api(`${endpoint}${endpoint.includes('?') ? '&' : '?'}per_page=100&page=${page}`);
      const batch = key ? response[key] : response;
      if (!Array.isArray(batch)) fail('invalid CI API list');
      items.push(...batch);
      if (batch.length < 100) return items;
    }
    fail('CI API list exceeds admission limit');
  };
  validateCiRun(run, identity);
  const workflow = api('actions/workflows/pr-ci.yml');
  if (workflow.id !== run.workflow_id || workflow.path !== '.github/workflows/pr-ci.yml' ||
      workflow.state !== 'active') fail('CI source workflow is not trusted');
  const comparison = api(`compare/${environment.EXPECTED_WORKFLOW_SHA}...${identity.headSha}?per_page=1`);
  if (!SHA.test(comparison.merge_base_commit?.sha ?? '')) fail('CI comparison base is invalid');
  validateCiDefinition(api(`git/trees/${identity.headSha}?recursive=1`),
    api(`git/trees/${comparison.merge_base_commit.sha}?recursive=1`));
  const pull = api(`pulls/${identity.prNumber}`);
  validateCiPull(pull, run, identity);
  if (requirePublic && pull.draft !== false) fail('hosted Security review requires a non-draft pull request');
  if (run.pull_requests?.length && !run.pull_requests.some(candidate => candidate.number === pull.number))
    fail('CI was associated with a different pull request');
  // A new PR, a reopen, a force-push back to an old head, or a rerun of the
  // same head must not allow the earlier successful run to admit any native consumer.
  validateCiFreshness(run, collect(
    `actions/workflows/${workflow.id}/runs?event=pull_request&head_sha=${identity.headSha}`, 'workflow_runs'));
  if (ciPredatesPullChange(run, pull, collect(`issues/${identity.prNumber}/timeline`))) fail('CI predates a PR lifecycle change');
  let producer;
  if (producerJob !== undefined) {
    if (typeof producerJob !== 'string' || !producerJob || !artifactNames) fail('CI producer selection is invalid');
    const jobs = collect(`actions/runs/${identity.runId}/jobs?filter=all`, 'jobs')
      .filter(job => job.name === producerJob);
    if (!jobs.length || jobs.some(job => !Number.isSafeInteger(job.run_attempt) ||
        job.run_attempt < 1 || job.run_attempt > run.run_attempt)) fail('CI producer attempt is invalid');
    const latestAttempt = Math.max(...jobs.map(job => job.run_attempt));
    const latest = jobs.filter(job => job.run_attempt === latestAttempt);
    if (latest.length !== 1 || latest[0].run_id !== run.id || latest[0].head_sha !== run.head_sha ||
        latest[0].status !== 'completed' || latest[0].conclusion !== 'success') {
      fail('CI producer identity or successful conclusion is invalid');
    }
    producer = latest[0];
  }
  const available = collect(`actions/runs/${identity.runId}/artifacts`, 'artifacts');
  const artifacts = artifactNames
    ? artifactNames(run, producer).map(name => validateCiArtifact(available, run, name))
    : validateCiArtifacts(available, run);
  return { run, artifacts, identity: { runId: String(run.id), runAttempt: run.run_attempt, headSha: run.head_sha } };
}

export function validatePublicationRun(run, jobs, identity, { reportOnly = false } = {}) {
  if (identity.sameRepo !== true) fail('publication worker identity requires a same-repository PR');
  const worker = 'ghaw-pr-security.lock.yml';
  const title = `Security Repair ${identity.dispatchId}`;
  if (String(run.id) !== identity.runId || run.repository?.full_name !== identity.repository ||
      !SHA.test(identity.expectedWorkflowSha ?? '') ||
      run.head_sha !== identity.expectedWorkflowSha || run.path !== `.github/workflows/${worker}` ||
      run.event !== 'workflow_dispatch' || run.display_title !== title ||
      run.status !== 'completed' || run.conclusion !== 'success' ||
      !Number.isSafeInteger(run.run_attempt) || run.run_attempt < 1) {
    fail('publication worker identity or conclusion is invalid');
  }
  const required = ['agent', 'detection', 'safe_outputs', 'publication_gate'];
  if (reportOnly) required.push('complete_security_report');
  else required.push('finalize');
  for (const name of required) {
    const matches = jobs.filter(job => job.name === name);
    if (matches.length !== 1 || matches[0].run_id !== run.id ||
        matches[0].run_attempt !== run.run_attempt || matches[0].status !== 'completed' ||
        matches[0].conclusion !== 'success') fail('publication requires successful matching source jobs');
  }
  if (reportOnly) {
    const producer = jobs.find(job => job.name === 'agent');
    for (const name of ['Validate exact-head report and driver completion',
      'Verify report freshness before upload for detection', 'Upload validated Security report']) {
      const steps = producer.steps?.filter(step => step.name === name);
      if (steps?.length !== 1 || steps[0].status !== 'completed' || steps[0].conclusion !== 'success') {
        fail('publication requires successful native report producer steps');
      }
    }
    const completion = jobs.find(job => job.name === 'complete_security_report').steps
      ?.filter(step => step.name === 'Require unambiguous Security completion');
    if (completion?.length !== 1 || completion[0].status !== 'completed' || completion[0].conclusion !== 'success') {
      fail('publication requires successful normalized Security completion');
    }
  }
  validateDetectorExecutionJobs(jobs, run.id, run.run_attempt, { reportOnly });
  const gate = jobs.find(job => job.name === 'publication_gate');
  for (const name of ['Attest successful generated detector outcome', 'Upload trusted detector publication proof']) {
    const steps = gate.steps?.filter(step => step.name === name);
    if (steps?.length !== 1 || steps[0].status !== 'completed' || steps[0].conclusion !== 'success') {
      fail('publication requires successful native detector attestation steps');
    }
  }
}

export function validateDetectorExecutionJobs(jobs, runId, attempt, { reportOnly = false } = {}) {
  const matches = jobs.filter(job => job.name === 'detection' && job.run_id === Number(runId) &&
    job.run_attempt === Number(attempt) && job.status === 'completed' && job.conclusion === 'success');
  const required = reportOnly
    ? ['Stage exact public Security report for detection',
      'Execute threat detection with AWF', 'Attest native Security detector execution',
      'Upload trusted Security detector input receipt', 'Validate threat detection verdict files', 'Conclude threat detection']
    : ['Conclude detector for publication', 'Attest original detector outcomes on host', 'Upload trusted host detector completion'];
  for (const name of required) {
    const steps = matches.length === 1 ? matches[0].steps?.filter(step => step.name === name) : [];
    if (steps?.length !== 1 || steps[0].status !== 'completed' || steps[0].conclusion !== 'success') {
      fail('publication requires actual successful detector execution and conclusion steps');
    }
  }
}

export function createDetectorPublicationProof(environment, scope, reportBytes, patchBytes = '', evidence) {
  if (environment.DETECTION_SUCCESS !== 'true' || environment.DETECTION_CONCLUSION !== 'success' ||
      evidence?.executionOutcome !== 'success' || evidence?.conclusionOutcome !== 'success') {
    fail('publication requires explicit successful generated detector outputs');
  }
  const repository = environment.GITHUB_REPOSITORY;
  const runId = environment.GITHUB_RUN_ID;
  const attempt = environment.GITHUB_RUN_ATTEMPT;
  if (!/^[A-Za-z0-9_.-]+\/[A-Za-z0-9_.-]+$/.test(repository ?? '') ||
      !/^[1-9][0-9]*$/.test(runId ?? '') || !/^[1-9][0-9]*$/.test(attempt ?? '') ||
      !Number.isSafeInteger(Number(attempt)) || !SHA.test(environment.TRUSTED_SHA ?? '') ||
      environment.TRUSTED_SHA !== environment.EXPECTED_WORKFLOW_SHA ||
      !/^[1-9][0-9]*$/.test(environment.PR_NUMBER ?? '') ||
      scope.prNumber !== Number(environment.PR_NUMBER) || scope.headSha !== environment.EXPECTED_HEAD_SHA ||
      scope.observedBaseSha !== environment.EXPECTED_BASE_SHA ||
      scope.baseSha !== environment.COMPARISON_BASE_SHA) fail('detector publication identity is invalid');
  validateReport(JSON.parse(reportBytes), scope);
  const binding = {
    version: 2, repository, runId, runAttempt: Number(attempt), sourceJob: 'publication_gate',
    trustedWorkflowSha: environment.TRUSTED_SHA, prNumber: scope.prNumber,
    headSha: scope.headSha, baseSha: scope.observedBaseSha, comparisonBaseSha: scope.baseSha,
    scopeSha256: scope.scopeSha256, mode: scope.mode, repositoryRelation: scope.repositoryRelation,
    detectionSuccess: true, detectionConclusion: 'success',
    reportSha256: createHash('sha256').update(reportBytes).digest('hex'),
    patchSha256: createHash('sha256').update(patchBytes).digest('hex'),
  };
  const consumed = { ...binding, sourceJob: 'detection', detectorVersion: 'v0.5.1',
    detectorSourceSha: '230b061fde8539a492c6c7d4cb9c96d1b33323d3', executionExitCode: 0 };
  if (stableJson(evidence.consumed) !== stableJson(consumed)) fail('detector did not consume the exact final publication inputs');
  validateDetectorResult(evidence.result);
  return { ...binding, detectorVersion: consumed.detectorVersion,
    detectorSourceSha: consumed.detectorSourceSha, executionExitCode: 0, inputSourceJob: 'detection',
    executionOutcome: evidence.executionOutcome, conclusionOutcome: evidence.conclusionOutcome };
}

export function validateDetectorResult(result) {
  // v0.5.1 Result / WriteResultFile emits these five fields, including empty arrays.
  if (!result || typeof result !== 'object' || Array.isArray(result) ||
      Object.keys(result).sort().join(',') !== 'malicious_patch,prompt_injection,reasons,secret_leak,warnings' ||
      ['prompt_injection', 'secret_leak', 'malicious_patch'].some(key => result[key] !== false) ||
      !Array.isArray(result.reasons) || result.reasons.length !== 0 ||
      !Array.isArray(result.warnings) || result.warnings.length !== 0) {
    fail('detector result must be the pinned redacted clean verdict with no inspection warnings');
  }
}

export function validateDetectorPublicationProof(proof, run, scope, reportBytes, patchBytes, repository) {
  const binding = {
    version: 2, repository, runId: String(run.id), runAttempt: run.run_attempt, sourceJob: 'detection',
    trustedWorkflowSha: run.head_sha, prNumber: scope.prNumber, headSha: scope.headSha,
    baseSha: scope.observedBaseSha, comparisonBaseSha: scope.baseSha, scopeSha256: scope.scopeSha256,
    mode: scope.mode, repositoryRelation: scope.repositoryRelation, detectionSuccess: true, detectionConclusion: 'success',
    reportSha256: createHash('sha256').update(reportBytes).digest('hex'),
    patchSha256: createHash('sha256').update(patchBytes).digest('hex'), detectorVersion: 'v0.5.1',
    detectorSourceSha: '230b061fde8539a492c6c7d4cb9c96d1b33323d3', executionExitCode: 0,
  };
  const expected = createDetectorPublicationProof({
    DETECTION_SUCCESS: 'true', DETECTION_CONCLUSION: 'success', GITHUB_REPOSITORY: repository,
    GITHUB_RUN_ID: String(run.id), GITHUB_RUN_ATTEMPT: String(run.run_attempt),
    TRUSTED_SHA: run.head_sha, EXPECTED_WORKFLOW_SHA: run.head_sha, EXPECTED_BASE_SHA: scope.observedBaseSha,
    EXPECTED_HEAD_SHA: scope.headSha, COMPARISON_BASE_SHA: scope.baseSha, PR_NUMBER: String(scope.prNumber),
  }, scope, reportBytes, patchBytes, { executionOutcome: 'success', conclusionOutcome: 'success', consumed: binding,
    result: { prompt_injection: false, secret_leak: false, malicious_patch: false, reasons: [], warnings: [] } });
  if (stableJson(proof) !== stableJson(expected)) fail('detector publication attestation is invalid');
}

export function createRepairCommits(input, scope, patch, workspace) {
  const report = validateProposal(input, scope);
  if (publicationDecision(report) !== 'push') fail('repair commits require publishable source-reviewed proposals');
  if (git(['rev-parse', '--verify', scope.headSha], workspace).trim() !== scope.headSha) fail('reviewed repair head is unavailable');
  const directory = mkdtempSync(resolve(workspace, '.security-commits-'));
  const environment = { GIT_INDEX_FILE: resolve(directory, 'index') };
  const patchPath = resolve(directory, 'approved.patch');
  const proposed = report.findings.filter(finding => finding.fixDisposition.state === 'proposed');
  try {
    writeFileSync(patchPath, patch, { flag: 'wx' });
    git(['read-tree', scope.headSha], workspace, environment);
    git(['apply', '--cached', '--binary', patchPath], workspace, environment);
    const actualPaths = git(['diff', '--cached', '--name-only', '-z', scope.headSha], workspace, environment).split('\0').filter(Boolean);
    validatePatch(report, actualPaths, patch, scope);
    const finalTree = git(['write-tree'], workspace, environment).trim();
    const diff = git(['diff', '--cached', '--no-ext-diff', '--no-textconv', '--unified=0',
      '--inter-hunk-context=0', scope.headSha, '--'], workspace, environment);
    const edits = [];
    let path;
    let edit;
    let previous;
    const finish = () => {
      if (!edit) return;
      if (edit.removed.length !== edit.oldCount || edit.added.length !== edit.newCount) fail('repair commit hunk counts are invalid');
      const owners = proposed.filter(finding => finding.file === path && (edit.oldCount
        ? edit.start + 1 >= finding.startLine && edit.start + edit.oldCount <= finding.endLine
        : edit.start >= finding.startLine - 1 && edit.start <= finding.endLine));
      if (owners.length !== 1) fail('repair edits cannot be uniquely assigned to one finding; leave overlapping fixes blocked');
      edits.push({ ...edit, path, findingId: owners[0].id });
      edit = undefined;
    };
    for (const line of diff.split('\n')) {
      if (line.startsWith('diff --git ')) {
        finish();
        path = undefined;
      } else if (line.startsWith('+++ b/') && !edit) {
        path = validateRepairTargetPath(line.slice(6));
      } else if (line.startsWith('@@ ')) {
        finish();
        const match = /^@@ -(\d+)(?:,(\d+))? \+(\d+)(?:,(\d+))? @@/.exec(line);
        if (!match || !path) fail('repair commit hunk is invalid');
        const oldCount = Number(match[2] ?? 1);
        edit = { start: Number(match[1]) - (oldCount ? 1 : 0), oldCount,
          newCount: Number(match[4] ?? 1), removed: [], added: [] };
        previous = undefined;
      } else if (edit && line.startsWith('\\ No newline')) {
        if (!previous?.length) fail('repair newline marker has no source line');
        previous[previous.length - 1] = previous.at(-1).replace(/\n$/, '');
      } else if (edit && (line[0] === '-' || line[0] === '+')) {
        previous = line[0] === '-' ? edit.removed : edit.added;
        previous.push(`${line.slice(1)}\n`);
      } else if (edit && line !== '') {
        fail('repair commits require a context-free immutable diff');
      }
    }
    finish();
    if (!edits.length || proposed.some(finding => !edits.some(item => item.findingId === finding.id))) {
      fail('each proposed finding requires its own nonempty repair commit');
    }
    const originals = new Map(actualPaths.map(path => [
      path, git(['cat-file', 'blob', `${scope.headSha}:${path}`], workspace).match(/[^\n]*\n|[^\n]+$/g) ?? [],
    ]));
    for (const item of edits) {
      if (originals.get(item.path).slice(item.start, item.start + item.oldCount).join('') !== item.removed.join('')) {
        fail('repair commit removal differs from immutable source');
      }
    }
    git(['read-tree', scope.headSha], workspace, environment);
    let parent = scope.headSha;
    const included = new Set();
    const commits = [];
    for (const finding of proposed) {
      included.add(finding.id);
      for (const path of new Set(edits.filter(edit => edit.findingId === finding.id).map(edit => edit.path))) {
        const lines = [...originals.get(path)];
        const cumulative = edits.filter(edit => edit.path === path && included.has(edit.findingId)).sort((a, b) => b.start - a.start);
        for (const item of cumulative) lines.splice(item.start, item.oldCount, ...item.added);
        const blob = git(['hash-object', '-w', '--stdin'], workspace, environment, lines.join('')).trim();
        git(['update-index', '--add', '--cacheinfo', `100644,${blob},${path}`], workspace, environment);
      }
      const tree = git(['write-tree'], workspace, environment).trim();
      if (tree === git(['rev-parse', `${parent}^{tree}`], workspace).trim()) fail('proposed repair commit is empty');
      const commitSha = git(['-c', 'user.name=github-actions[bot]',
        '-c', 'user.email=41898282+github-actions[bot]@users.noreply.github.com',
        '-c', 'commit.gpgsign=false', 'commit-tree', tree, '-p', parent], workspace, environment,
      `Propose security fix: ${finding.rule}\n\nFinding: ${finding.id}\n\nCo-authored-by: Copilot <223556219+Copilot@users.noreply.github.com>\n`).trim();
      commits.push({ findingId: finding.id, commitSha });
      parent = commitSha;
    }
    if (git(['rev-parse', `${parent}^{tree}`], workspace).trim() !== finalTree) fail('individual repair commits do not reproduce the approved final tree');
    return { headSha: scope.headSha, publishedHeadSha: parent, patchSha256: report.review.patchSha256, commits };
  } finally {
    rmSync(directory, { recursive: true, force: true });
  }
}

export function validateCiWarningProposals(bytes, report, scope, environment = process.env) {
  if (typeof bytes !== 'string' || Buffer.byteLength(bytes, 'utf8') > 16 * 1024 * 1024 ||
      createHash('sha256').update(bytes).digest('hex') !== report.ciWarningDispositionsSha256) {
    fail('CI warning proposals do not match the completed review');
  }
  const proposals = JSON.parse(bytes);
  if (proposals.version !== 1 || proposals.ci?.headSha !== scope.headSha ||
      proposals.ci.runId !== environment.CI_RUN_ID ||
      proposals.ci.runAttempt !== Number(environment.CI_RUN_ATTEMPT) ||
      !Array.isArray(proposals.findings)) fail('CI warning proposal identity does not match');
  const ids = new Set();
  for (const item of proposals.findings) {
    if (!/^CISEC-[0-9A-F]{16}$/.test(item.id ?? '') || ids.has(item.id) ||
        !['fix', 'ignore'].includes(item.decision) ||
        !['introduced', 'existing-related', 'unrelated', 'uncertain'].includes(item.relatedToPr)) {
      fail('invalid or duplicate CI warning proposal');
    }
    ids.add(item.id);
    text(item.reason, 'CI warning reason', 500);
    text(item.proposal, 'CI warning proposal', 600);
  }
  return proposals;
}

export function preparePublication({ environment = process.env, request, paths = option, workspace } = {}) {
  const repository = environment.GITHUB_REPOSITORY;
  const pr = environment.PR_NUMBER;
  const runId = environment.RUN_ID;
  const head = environment.EXPECTED_HEAD_SHA;
  const base = environment.EXPECTED_BASE_SHA;
  const expectedWorkflowSha = environment.EXPECTED_WORKFLOW_SHA;
  if (!/^[A-Za-z0-9_.-]+\/[A-Za-z0-9_.-]+$/.test(repository ?? '') ||
      !/^[1-9][0-9]*$/.test(pr ?? '') || !/^[1-9][0-9]*$/.test(runId ?? '') ||
      !SHA.test(head ?? '') || !SHA.test(base ?? '') || !SHA.test(expectedWorkflowSha ?? '') ||
      !['true', 'false'].includes(environment.SAME_REPO)) fail('publication inputs are invalid');
  const api = request ?? (endpoint => JSON.parse(capturedCommand('gh', ['api', `/repos/${repository}${endpoint ? `/${endpoint}` : ''}`], {
    encoding: 'utf8', timeout: 30_000, maxBuffer: 16 * 1024 * 1024,
  })));
  const sameRepo = environment.SAME_REPO === 'true';
  if (environment.CI_RUN_ID) verifyCiSecurity({ environment, request: api });
  const validateLivePublicationIdentity = pull => {
    if (pull.head?.sha !== head || pull.base?.sha !== base ||
        (pull.head?.repo?.full_name === repository) !== sameRepo ||
        pull.head?.ref !== environment.HEAD_REF) fail('stale publication identity');
  };
  validateLivePublicationIdentity(api(`pulls/${pr}`));
  const run = api(`actions/runs/${runId}`);
  const jobs = [];
  for (let page = 1; ; page++) {
    const batch = api(`actions/runs/${runId}/attempts/${run.run_attempt}/jobs?per_page=100&page=${page}`).jobs;
    if (!Array.isArray(batch) || page > 20) fail('publication jobs are invalid');
    jobs.push(...batch);
    if (batch.length < 100) break;
  }
  validatePublicationRun(run, jobs, {
    repository, runId, expectedWorkflowSha, sameRepo, dispatchId: environment.DISPATCH_ID,
  });
  const scope = JSON.parse(readFileSync(paths('--scope'), 'utf8'));
  if (scope.prNumber !== Number(pr) || scope.headSha !== head || scope.observedBaseSha !== base ||
      scope.repositoryRelation !== (sameRepo ? 'same-repo' : 'fork') ||
      scope.mode !== (sameRepo ? 'repair' : 'guide')) fail('publication scope does not match controller identity');
  const directory = paths('--artifacts');
  const output = paths('--output');
  const reportBytes = readFileSync(resolve(directory, 'security-findings.validated.json'), 'utf8');
  const input = JSON.parse(reportBytes);
  const report = validateReport(input, scope);
  let ciWarningBytes;
  if (environment.CI_RUN_ID) {
    ciWarningBytes = readFileSync(resolve(directory, 'security-ci-warning-dispositions.json'), 'utf8');
    validateCiWarningProposals(ciWarningBytes, report, scope, environment);
  }
  const patchPath = resolve(directory, 'security-repair.patch');
  let patch = '';
  if (sameRepo) patch = readFileSync(patchPath, 'utf8');
  const artifacts = [];
  for (let page = 1; ; page++) {
    const batch = api(`actions/runs/${runId}/artifacts?per_page=100&page=${page}`).artifacts;
    if (!Array.isArray(batch) || page > 20) fail('publication artifacts are invalid');
    artifacts.push(...batch);
    if (batch.length < 100) break;
  }
  const detectorName = `ghaw-pr-security-detector-proof-${runId}-${run.run_attempt}-${pr}`;
  const detectorArtifacts = artifacts.filter(item => item.name === detectorName && !item.expired);
  if (detectorArtifacts.length !== 1 || detectorArtifacts[0].workflow_run?.id !== run.id ||
      detectorArtifacts[0].workflow_run?.head_sha !== expectedWorkflowSha) fail('trusted detector proof artifact is missing or mismatched');
  const detectorProof = JSON.parse(readFileSync(paths('--detector-proof'), 'utf8'));
  validateDetectorPublicationProof(detectorProof, run, scope, reportBytes, patch, repository);
  if (report.patch.length > 0) {
    validateRepairScope(scope);
    validateRepairChanges(scope, patch);
    const directory = mkdtempSync(resolve(workspace ?? process.cwd(), '.security-publication-index-'));
    const environment = { GIT_INDEX_FILE: resolve(directory, 'index') };
    let authorizedTree;
    try {
      git(['read-tree', head], workspace, environment);
      git(['apply', '--cached', '--binary', patchPath], workspace, environment);
      const raw = git(['diff', '--cached', '--name-status', '-z', head], workspace, environment);
      const files = parseNameStatus(raw);
      if (files.some(file => file.status !== 'M')) fail('publication patch changes file status');
      for (const file of files) {
        if (!/^100644 blob /.test(git(['ls-tree', head, '--', file.path], workspace)) ||
            !/^100644 /.test(git(['ls-files', '--stage', '--', file.path], workspace, environment))) fail('publication patch changes file type or mode');
      }
      validateRepairChanges(scope, git(['diff', '--cached', '--no-ext-diff', '--no-textconv', '--unified=0',
        '--inter-hunk-context=0', head, '--'], workspace, environment));
      validatePatch(report, files.map(file => file.path), patch, scope);
      authorizedTree = git(['write-tree'], workspace, environment).trim();
    } finally {
      rmSync(directory, { recursive: true, force: true });
    }
    git(['read-tree', authorizedTree], workspace);
  } else if (patch !== '') fail('unreported publication patch');
  validateLivePublicationIdentity(api(`pulls/${pr}`));
  const decision = publicationDecision(report);
  writeFileSync(resolve(output, 'security-scope.json'), `${JSON.stringify(scope, null, 2)}\n`, { flag: 'wx' });
  writeFileSync(resolve(output, 'security-findings.json'), `${JSON.stringify(report, null, 2)}\n`, { flag: 'wx' });
  if (ciWarningBytes !== undefined) writeFileSync(resolve(output, 'security-ci-warning-dispositions.json'), ciWarningBytes, { flag: 'wx' });
  writeFileSync(resolve(output, 'security-summary.md'), validateSummaryMarkdown(report), { flag: 'wx' });
  writeFileSync(resolve(output, 'security-repair.patch'), patch, { flag: 'wx' });
  const blocking = report.findings.some(f => f.severity === 'high' && f.fixDisposition.state !== 'proposed');
  writeFileSync(resolve(output, 'security-status.txt'), blocking ? 'blocking\n' : 'pass\n', { flag: 'wx' });
  appendFileSync(environment.GITHUB_OUTPUT, `publication=${decision}\npatch_sha256=${createHash('sha256').update(patch).digest('hex')}\ndetector_attested=true\nreview_blocking=${blocking}\n`);
}

function option(name) {
  const index = process.argv.indexOf(name);
  if (index < 0 || index + 1 >= process.argv.length) fail(`missing ${name}`);
  return process.argv[index + 1];
}

function main() {
  const command = process.argv[2];
  if (command === 'check-ci-warning-proposals') {
    const scope = JSON.parse(readFileSync(option('--scope'), 'utf8'));
    const report = validateProposal(JSON.parse(readFileSync(option('--report'), 'utf8')), scope);
    validateCiWarningProposals(readFileSync(option('--warnings'), 'utf8'), report, scope);
    return;
  }
  if (command === 'check-driver-completion') {
    const scope = JSON.parse(readFileSync(option('--scope'), 'utf8'));
    const reportBytes = readFileSync(option('--report'));
    const completionPath = option('--completion');
    const stat = lstatSync(completionPath);
    if (!stat.isFile() || stat.isSymbolicLink() || realpathSync(completionPath) !== resolve(completionPath) ||
        stat.size > 1024) fail('driver completion must be a bounded regular file');
    const completion = JSON.parse(readFileSync(completionPath, 'utf8'));
    if (stableJson(completion) !== stableJson({
      version: 1, headSha: scope.headSha, scopeSha256: scope.scopeSha256,
      reportSha256: createHash('sha256').update(reportBytes).digest('hex'),
    })) fail('successful driver completion does not match the report and scope');
    validateProposal(JSON.parse(reportBytes), scope);
    return;
  }
  if (command === 'commit-repairs') {
    const scope = JSON.parse(readFileSync(option('--scope'), 'utf8'));
    const report = JSON.parse(readFileSync(option('--report'), 'utf8'));
    const receipt = createRepairCommits(report, scope, readFileSync(option('--patch'), 'utf8'), process.cwd());
    writeFileSync(option('--output'), `${JSON.stringify(receipt, null, 2)}\n`, { flag: 'wx' });
    return;
  }
  if (command === 'attest-detector') {
    const scope = JSON.parse(readFileSync(option('--scope'), 'utf8'));
    const runId = process.env.GITHUB_RUN_ID;
    const attempt = process.env.GITHUB_RUN_ATTEMPT;
    if (!/^[1-9][0-9]*$/.test(runId ?? '') || !/^[1-9][0-9]*$/.test(attempt ?? '')) fail('invalid detector run identity');
    const jobs = JSON.parse(capturedCommand('gh', ['api',
      `/repos/${process.env.GITHUB_REPOSITORY}/actions/runs/${runId}/attempts/${attempt}/jobs?per_page=100`],
    { encoding: 'utf8', timeout: 30_000, maxBuffer: 1024 * 1024 }));
    if (jobs.total_count > 100 || !Array.isArray(jobs.jobs)) fail('invalid detector source jobs');
    validateDetectorExecutionJobs(jobs.jobs, runId, attempt);
    const completion = JSON.parse(readFileSync(option('--host-completion'), 'utf8'));
    if (completion.conclusionExitCode !== 0) fail('native host detector conclusion failed');
    const proof = createDetectorPublicationProof(process.env, scope,
      readFileSync(option('--report'), 'utf8'),
      scope.mode === 'repair' ? readFileSync(option('--patch'), 'utf8') : '', {
        executionOutcome: completion.executionOutcome, conclusionOutcome: completion.conclusionOutcome,
        consumed: completion.binding, result: completion.result,
      });
    writeFileSync(option('--output'), `${JSON.stringify(proof, null, 2)}\n`, { flag: 'wx' });
    return;
  }
  if (command === 'prepare-publication') {
    preparePublication();
    return;
  }
  if (command === 'scope') {
    const observedBase = option('--base').toLowerCase();
    const head = option('--head').toLowerCase();
    git(['cat-file', '-e', `${observedBase}^{commit}`]);
    git(['cat-file', '-e', `${head}^{commit}`]);
    const base = git(['merge-base', observedBase, head]).trim().toLowerCase();
    if (!SHA.test(base)) fail('could not resolve a comparison merge base');
    const raw = git(['diff', '--no-ext-diff', '--no-textconv', '--name-status', '-z', '--find-renames', base, head]);
    const inputs = buildScope(base, head, Number(option('--pr')), option('--relation'), raw, observedBase, option('--mode'));
    const scope = buildScope(base, head, inputs.prNumber, inputs.repositoryRelation, raw, observedBase,
      inputs.mode, readImmutableHunks(inputs));
    writeFileSync(option('--output'), `${JSON.stringify(scope, null, 2)}\n`, { flag: 'wx' });
    return;
  }
  if (command === 'validate') {
    const scope = JSON.parse(readFileSync(option('--scope'), 'utf8'));
    const report = validateReport(JSON.parse(readFileSync(option('--report'), 'utf8')), scope);
    if (process.env.CI_RUN_ID) {
      validateCiWarningProposals(readFileSync(option('--ci-warnings'), 'utf8'), report, scope);
    }
    if (scope.mode === 'repair') {
      const modified = git(['diff', '--no-ext-diff', '--no-textconv', '--name-only', '-z', scope.headSha]).split('\0').filter(Boolean);
      const untracked = git(['ls-files', '--others', '--exclude-standard', '-z']).split('\0').filter(Boolean);
      if (untracked.length > 0) {
        fail(`automatic repair cannot include untracked files: ${untracked.join(', ')}`);
      }
      const patchText = git(['diff', '--no-ext-diff', '--no-textconv', '--binary', '--full-index', scope.headSha]);
      validatePatch(report, modified, patchText, scope);
    }
    writeFileSync(option('--validated'), `${JSON.stringify(report, null, 2)}\n`, { flag: 'wx' });
    writeFileSync(option('--summary'), validateSummaryMarkdown(report), { flag: 'wx' });
    writeFileSync(option('--status'), report.findings.some(finding => finding.severity === 'high' && finding.fixDisposition.state !== 'proposed') ? 'blocking\n' : 'pass\n', { flag: 'wx' });
    return;
  }
  if (command === 'check-report') {
    const scope = JSON.parse(readFileSync(option('--scope'), 'utf8'));
    const report = JSON.parse(readFileSync(option('--report'), 'utf8'));
    if (scope.mode === 'repair') validateProposal(report, scope);
    else validateReport(report, scope);
    console.log('Report contract is valid; builds and tests belong to the original PR reviewer.');
    return;
  }
  if (command === 'verify-credentials') {
    verifyCredentialFree(option('--workspace'));
    console.log('Git credential postcondition verified.');
    return;
  }
  if (command === 'init-report') {
    const scope = JSON.parse(readFileSync(option('--scope'), 'utf8'));
    writeFileSync(option('--output'), `${JSON.stringify(createReportTemplate(scope), null, 2)}\n`, { flag: 'wx' });
    return;
  }
  if (command === 'stage-repair') {
    const report = JSON.parse(readFileSync(option('--report'), 'utf8'));
    stageRepairFiles(report, option('--source'), option('--target'));
    return;
  }
  if (command === 'validate-proposal') {
    const scope = JSON.parse(readFileSync(option('--scope'), 'utf8'));
    const report = validateProposal(JSON.parse(readFileSync(option('--report'), 'utf8')), scope);
    const modified = git(['diff', '--no-ext-diff', '--no-textconv', '--name-only', '-z', scope.headSha]).split('\0').filter(Boolean);
    const untracked = git(['ls-files', '--others', '--exclude-standard', '-z']).split('\0').filter(Boolean);
    if (untracked.length > 0) fail('repair proposal cannot include untracked files');
    validatePatch(report, modified, git(['diff', '--no-ext-diff', '--no-textconv', '--binary', '--full-index', scope.headSha]), scope);
    writeFileSync(option('--output'), `${JSON.stringify(report, null, 2)}\n`, { flag: 'wx' });
    return;
  }
  if (command === 'validate-repair-scope') {
    validateRepairScope(JSON.parse(readFileSync(option('--scope'), 'utf8')));
    return;
  }
  if (command === 'validate-output') {
    const report = JSON.parse(readFileSync(option('--validated'), 'utf8'));
    validateQueuedOutput(report, JSON.parse(readFileSync(option('--agent-output'), 'utf8')));
    return;
  }
  if (command === 'enforce') {
    const status = readFileSync(option('--status'), 'utf8').trim();
    if (status === 'blocking') {
      console.error('One or more HIGH security findings remain blocking.');
      process.exitCode = 2;
    } else if (status !== 'pass') {
      fail('invalid enforcement status');
    }
    return;
  }
  fail('expected scope, init-report, check-report, check-driver-completion, validate-proposal, validate-repair-scope, stage-repair, commit-repairs, validate, validate-output, or enforce command');
}

if (process.argv[1] === fileURLToPath(import.meta.url)) {
  try {
    main();
  } catch (error) {
    console.error(`security-review: ${error.message}`);
    process.exitCode = 1;
  }
}
