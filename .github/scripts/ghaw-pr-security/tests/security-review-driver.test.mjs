import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { execFileSync } from 'node:child_process';
import { existsSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';
import test from 'node:test';
import {
  buildScope, createReportTemplate, submitSecurityReport, validateCandidate, validateProposal, validateReport,
  SECURITY_REPORT_MAX_BYTES, serializeSecurityReport, readSecurityDiff, readSecuritySource,
  readImmutableHunks, inspectSecurityRepair, writeSecurityRepair, securityDiffPage,
} from '../../../skills/pr-security/scripts/security-review.mjs';
import { restoreTrustedInputs } from '../restore-security-review-trusted-inputs.mjs';
import { proposeWarningDecisions, readWarningPage } from '../../../skills/pr-security/scripts/ci-security.mjs';
import { collectSarif } from '../../../../build/scripts/ci-security-analysis.mjs';
import {
  buildPhaseArguments, parseTranscript, runSecurityReviewDriver, validateCompleteDiffCoverage,
  validateReviewerTranscript as validateTranscript,
} from '../security-review-driver.mjs';

const BASE = '1'.repeat(40);
const HEAD = '2'.repeat(40);
const PATH = 'tools/wta/src/master/mod.rs';
const PATCH = `diff --git a/${PATH} b/${PATH}\n--- a/${PATH}\n+++ b/${PATH}\n@@ -1 +1 @@\n-Changed source.\n+Bound owner.\n`;
const DIGEST = createHash('sha256').update(PATCH).digest('hex');
const DIFF = `diff --git a/${PATH} b/${PATH}\n@@ -1,2 +1,2 @@\n-Original source.\n+Changed source.\n Context.\n`;
const SUMMARY_MD = '## Security review\n\nNo source repair proposed.\n\n| Severity | Status/Fix | Finding | Location | Evidence/Reason | Validation | Commit |\n| --- | --- | --- | --- | --- | --- | --- |\n| — | No findings | — | — | Immutable source reviewed | No build or test run | — |\n';
const PROPOSAL_MD = '## Security review\n\nOne HIGH source-approved proposal.\n\n| Severity | Status/Fix | Finding | Location | Evidence/Reason | Validation | Commit |\n| --- | --- | --- | --- | --- | --- | --- |\n| HIGH | Proposed fix | Owner binding | tools/wta/src/master/mod.rs | Source-reviewed lookup | Original PR reviewer owns validation | {{commit:1}} |\n\nProposed fixes are not built or tested by this workflow. The original PR reviewer (human or agent) owns build/test validation and may revert the dedicated fix commit.\n';
const scope = buildScope(BASE, HEAD, 17, 'same-repo', `M\0${PATH}\0`, BASE, 'repair', [{
  path: PATH, headLineCount: 2, baseMode: '100644', headMode: '100644', baseType: 'blob', headType: 'blob',
  hunks: [{ baseStart: 1, baseCount: 1, headStart: 1, headCount: 1 }],
}]);
const inspection = { headSha: HEAD, patchSha256: DIGEST, patch: PATCH, paths: [PATH] };

test('report authoring is transport-neutral; the hosted workflow retains the wire mapping', () => {
  const load = path => readFileSync(new URL(`../../../${path}`, import.meta.url), 'utf8');
  const skill = load('skills/pr-security/SKILL.md');
  const profile = load('agents/security.agent.md');
  const prompt = load('workflows/ghaw-pr-security.md').split(/\r?\n---\r?\n/).at(-1);
  assert.doesNotMatch(skill, /submit-security-report|\/tmp\/gh-aw/);
  assert.match(skill, /submit the complete JSON separately from the\s+public Markdown/);
  assert.match(skill, /Require acceptance from the caller-approved report capability/);
  assert.doesNotMatch(profile.split(/\r?\n---\r?\n/).at(-1), /`noop`|submit-security-report/);
  assert.doesNotMatch(profile, /mcpscripts\/|safeoutputs\/|\/tmp\/gh-aw/);
  assert.match(prompt, /`submit-security-report`, as separate `report_json` and `summary_markdown`/);
  assert.match(prompt, /`complete_security_report` once after acceptance, followed by exactly one terminal\r?\n`noop`/);
  assert.match(prompt, /in `guide` mode/);
  assert.match(prompt, /omit commit\s+placeholders/);
});

function sourceForRange(revision, path, start, end) {
  return Array.from({ length: end - start + 1 }, (_, index) => {
    const line = start + index;
    return `${line}: ${line === 1 ? (revision === 'base' ? 'Original source.' : 'Changed source.') : 'Context.'}`;
  }).join('\n');
}

function validateReviewerTranscript(output, scope, inspection, originalDiff, paths, diffForPaths = () => DIFF,
  findings = candidate().findings, readSource = sourceForRange) {
  return validateTranscript(output, scope, inspection, originalDiff, paths, diffForPaths, findings, readSource);
}

function candidate() {
  return {
    ...createReportTemplate(scope), summary: 'A localized HIGH-confidence repair is proposed.', summaryMarkdown: PROPOSAL_MD,
    review: { status: 'pending', reviewer: 'security-repair-verifier', evidence: 'Trusted driver review has not run.' },
    findings: [{
      rule: 'session-route-target-binding', severity: 'high', confidence: 'high', category: 'session-routing',
      file: PATH, startLine: 1, endLine: 2, observed: 'A changed route omits its owner check.',
      expected: 'Bind the route to its owner.', impact: 'A request can reach a different session.',
      evidence: [{ kind: 'source-trace', reference: `${PATH}:1-2`, detail: 'Changed lookup skips the owner check.' }],
      proposedFix: 'Restore the owner check.', validation: 'Run the focused wrong-owner test on Windows.',
      fixDisposition: { state: 'proposed', reason: 'Awaiting independent source review; original PR reviewer owns build/test validation.' },
    }],
    patch: [{ path: PATH, summary: 'Restore the owner-bound lookup.' }],
  };
}

function nativeResponse(value) {
  const text = JSON.stringify(value);
  return { content: text, contents: [{ type: 'text', text }] };
}

function diffReceipt(value) {
  return { version: 1, offset: 0, totalLength: value.diff.length, nextOffset: null, ...value };
}

function setNativeResult(event, value, diff = false) {
  event.data.result = nativeResponse(diff ? diffReceipt(value) : value);
}

function call(name, value, args = {}, success = true, id = name) {
  if (name === 'mcpscripts-read_security_diff') value = diffReceipt(value);
  return [
    { type: 'tool.execution_start', data: { toolCallId: id, toolName: name, arguments: args,
      ...(name.startsWith('mcpscripts-') ? { mcpServerName: 'mcpscripts', mcpToolName: name.slice('mcpscripts-'.length) } : {}),
    } },
    { type: 'tool.execution_complete', data: { toolCallId: id, success, result: nativeResponse(value) } },
  ];
}

function terminal() {
  return { type: 'result', exitCode: 0, sessionId: 'deterministic-test-session', usage: {} };
}

function output(events) {
  return `${events.map(event => JSON.stringify(event)).join('\n')}\n`;
}

function reviewerEvents() {
  return [
    ...call('mcpscripts-read_security_diff', { baseSha: BASE, headSha: HEAD, diff: DIFF }, { paths_json: '[]' }),
    ...call('mcpscripts-read_security_source', { revision: 'base', path: PATH, source: sourceForRange('base', PATH, 1, 2) },
      { revision: 'base', path: PATH, start_line: 1, end_line: 2 }),
    ...call('mcpscripts-read_security_source', { revision: 'head', path: PATH, source: sourceForRange('head', PATH, 1, 2) },
      { revision: 'head', path: PATH, start_line: 1, end_line: 2 }).map(event => ({
      ...event, data: { ...event.data, toolCallId: 'head-source' },
    })),
    ...call('mcpscripts-inspect_security_repair', inspection),
    { type: 'assistant.message', data: { phase: 'final_answer', content: JSON.stringify({
      status: 'SOURCE_PASS', headSha: HEAD, patchSha256: DIGEST,
      evidence: 'Independent native source reads prove the localized repair; tests have not run.',
    }), toolRequests: [] } },
    { ...terminal(), sessionId: 'independent-test-session' },
  ];
}

test('line-one native reads plus view cannot authorize a finding at line twenty', () => {
  const events = reviewerEvents();
  for (const index of [2, 4]) events[index].data.arguments.end_line = 1;
  events.splice(8, 0, ...call('view', { content: '20: Real finding proof.' }));
  const finding = { ...candidate().findings[0], startLine: 20, endLine: 20 };
  assert.throws(() => validateReviewerTranscript(output(events), scope, inspection, DIFF, [PATH],
    () => DIFF, [finding], () => '1: Original source.'), /source.*coverage/);
});

function rangeEvents(ranges, diff = DIFF) {
  const events = reviewerEvents().filter(event => !['mcpscripts-read_security_source', 'head-source']
    .includes(event.data?.toolCallId));
  setNativeResult(events[1], { baseSha: BASE, headSha: HEAD, diff }, true);
  ranges.forEach(([revision, start, end], index) => {
    const pair = call('mcpscripts-read_security_source', {
      path: PATH, revision, source: sourceForRange(revision, PATH, start, end),
    }, { path: PATH, revision, start_line: start, end_line: end })
      .map(event => ({ ...event, data: { ...event.data, toolCallId: `range-${index}` } }));
    events.splice(2, 0, ...pair);
  });
  return events;
}

test('fragment unions cover every finding and legitimate view context remains allowed', () => {
  const findings = [candidate().findings[0], {
    ...candidate().findings[0], startLine: 20, endLine: 21,
  }];
  const events = rangeEvents([['base', 1, 2], ['head', 1, 2],
    ['base', 20, 20], ['base', 21, 21], ['head', 20, 20], ['head', 21, 21]]);
  events.splice(2, 0, ...call('view', { content: 'Supplementary context.' }));
  assert.equal(validateReviewerTranscript(output(events), scope, inspection, DIFF, [PATH],
    () => DIFF, findings).status, 'SOURCE_PASS');
  const missing = rangeEvents([['base', 1, 2], ['head', 1, 2], ['base', 20, 21], ['head', 20, 20]]);
  assert.throws(() => validateReviewerTranscript(output(missing), scope, inspection, DIFF, [PATH],
    () => DIFF, findings), /source.*coverage/);
});

test('insertions and deletions require offset-mapped base context, not head coordinates', () => {
  for (const [hunk, baseStart] of [
    ['@@ -5,3 +5,5 @@', 18], ['@@ -5,5 +5,3 @@', 22],
    ['@@ -5,0 +6,2 @@', 18], ['@@ -6,2 +5,0 @@', 22],
  ]) {
    const diff = `diff --git a/${PATH} b/${PATH}\n${hunk}\n`;
    const findings = [{ ...candidate().findings[0], startLine: 20, endLine: 21 }];
    const events = rangeEvents([['head', 20, 20], ['head', 21, 21],
      ['base', baseStart, baseStart + 1]], diff);
    assert.equal(validateReviewerTranscript(output(events), scope, inspection, diff, [PATH],
      () => diff, findings).status, 'SOURCE_PASS');
    const wrong = rangeEvents([['head', 20, 21], ['base', 20, 21]], diff);
    assert.throws(() => validateReviewerTranscript(output(wrong), scope, inspection, diff, [PATH],
      () => diff, findings), /source.*coverage/);
  }
});

test('inserted finding requires the original hunk basis and rejects forged or incomplete reads', () => {
  const diff = `diff --git a/${PATH} b/${PATH}\n@@ -5,3 +5,5 @@\n`;
  const findings = [{ ...candidate().findings[0], startLine: 8, endLine: 9 }];
  const ranges = [['head', 8, 9], ['base', 5, 6], ['base', 7, 7]];
  assert.equal(validateReviewerTranscript(output(rangeEvents(ranges, diff)), scope, inspection, diff, [PATH],
    () => diff, findings).status, 'SOURCE_PASS');
  for (const mutate of [
    events => { events[3].data.success = false; },
    events => { events[2].data.arguments.path = 'tools/wta/src/wrong.rs'; },
    events => { events[2].data.arguments.revision = 'head'; },
    events => { events[3].data.result.content = JSON.stringify({ path: PATH, revision: 'base', source: 'Output truncated' }); },
    events => { events[3].data.result.content = JSON.stringify({ path: PATH, revision: 'base', source: '7: Wrong blob' }); },
  ]) {
    const events = rangeEvents(ranges, diff);
    mutate(events);
    assert.throws(() => validateReviewerTranscript(output(events), scope, inspection, diff, [PATH],
      () => diff, findings), /source.*coverage/);
  }
});

function withFixture(run) {
  const directory = resolve('scratch');
  mkdirSync(directory, { recursive: true });
  const root = mkdtempSync(join(directory, 'security-driver-fixture-'));
  try {
    const workspace = join(root, 'candidate');
    mkdirSync(workspace);
    execFileSync('git', ['init', '--quiet'], { cwd: workspace });
    execFileSync('git', ['-c', 'user.name=Fixture', '-c', 'user.email=fixture@example.invalid',
      'commit', '--quiet', '--allow-empty', '-m', 'Fixture'], { cwd: workspace });
    const reportDirectory = join(root, 'collected', 'agent');
    mkdirSync(reportDirectory, { recursive: true });
    const reportPath = join(reportDirectory, 'report.json');
    const scopePath = join(root, 'scope.json');
    const binary = join(root, 'copilot.exe');
    const profileSource = join(root, 'profile');
    mkdirSync(profileSource);
    writeFileSync(join(profileSource, 'settings.json'), '{"builtInAgents":{"rubberDuck":false}}');
    writeFileSync(join(profileSource, 'mcp-config.json'), '{"mcpServers":{"fixture":{}}}');
    writeFileSync(binary, 'Fake process fixture; never executed.');
    writeFileSync(scopePath, JSON.stringify(scope));
    writeFileSync(reportPath, JSON.stringify(createReportTemplate(scope)));
    return run({ workspace, reportPath, scopePath, binary, profileSource, privateRoot: join(root, 'private') });
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
}

function withSourceFixture(baseContent, headContent, run) {
  return withFixture(({ workspace }) => {
    const git = (args, input) => execFileSync('git', ['--no-pager', ...args],
      { cwd: workspace, input, encoding: 'utf8', timeout: 30_000 });
    git(['init', '--quiet']);
    const tree = content => {
      const blob = git(['hash-object', '-w', '--stdin'], content).trim();
      git(['update-index', '--add', '--cacheinfo', `100644,${blob},${PATH}`]);
      return git(['write-tree']).trim();
    };
    const baseSha = tree(baseContent);
    const headSha = tree(headContent);
    const current = buildScope(baseSha, headSha, 17, 'same-repo', `M\0${PATH}\0`, baseSha, 'repair');
    return run(current, workspace);
  });
}

function sourceFixtureEvents(current, diff, ranges) {
  const events = rangeEvents(ranges.map(([revision, start, end]) => [revision, start, end]), diff);
  const starts = new Map();
  for (const event of events) {
    if (event.type === 'tool.execution_start') starts.set(event.data.toolCallId, event.data);
    if (event.type === 'tool.execution_complete') {
      const start = starts.get(event.data.toolCallId);
      const data = JSON.parse(event.data.result.content);
      if (start.toolName === 'mcpscripts-read_security_diff') {
        data.baseSha = current.baseSha;
        data.headSha = current.headSha;
      } else if (start.toolName === 'mcpscripts-read_security_source') {
        data.source = ranges.find(([revision, first, last]) => revision === start.arguments.revision &&
          first === start.arguments.start_line && last === start.arguments.end_line)[3];
      } else if (start.toolName === 'mcpscripts-inspect_security_repair') data.headSha = current.headSha;
      setNativeResult(event, data);
    }
    if (event.type === 'assistant.message') {
      const response = JSON.parse(event.data.content);
      response.headSha = current.headSha;
      event.data.content = JSON.stringify(response);
    }
  }
  return events;
}

test('real multi-hunk absolute coordinates retain all preceding line deltas without double accumulation', () => {
  const original = Array.from({ length: 200 }, (_, index) => `Original line ${index + 1}`);
  for (const secondInsertion of [false, true]) {
    const changed = [...original];
    changed.splice(4, 0, 'Inserted first line', 'Inserted second line');
    if (secondInsertion) changed.splice(101, 0, 'Inserted later line');
    else changed[101] = 'Changed original line 100';
    withSourceFixture(`${original.join('\n')}\n`, `${changed.join('\n')}\n`, (current, workspace) => {
      const diff = readSecurityDiff(current, [], workspace);
      const hunks = [...diff.matchAll(/^@@ -(\d+),(\d+) \+(\d+),(\d+) @@/gm)];
      assert.equal(hunks.length, 2);
      const delta = secondInsertion ? 3 : 2;
      assert.equal(Number(hunks[1][3]) - Number(hunks[1][1]), 2);
      const findingLine = 175;
      const baseLine = findingLine - delta;
      const findings = [{ ...candidate().findings[0], startLine: findingLine, endLine: findingLine }];
      const events = base => sourceFixtureEvents(current, diff, [
        ['head', findingLine, findingLine, readSecuritySource(current, 'head', PATH, findingLine, findingLine, workspace)],
        ['base', base, base, readSecuritySource(current, 'base', PATH, base, base, workspace)],
      ]);
      const validate = base => validateTranscript(output(events(base)), current,
        { ...inspection, headSha: current.headSha }, diff, [PATH],
        paths => readSecurityDiff(current, paths, workspace), findings,
        (revision, path, start, end) => readSecuritySource(current, revision, path, start, end, workspace));
      assert.equal(validate(baseLine).status, 'SOURCE_PASS');
      assert.throws(() => validate(findingLine), /source.*coverage/);
      assert.throws(() => validate(baseLine - 2), /source.*coverage/);
    });
  }
});

test('real Git pure deletions require deleted base rows at internal, first-line, and EOF anchors', () => {
  const original = Array.from({ length: 300 }, (_, index) => `Original line ${index + 1}`);
  for (const [name, removeAt, removeCount, findingStart, findingEnd] of [
    ['internal', 50, 130, 51, 52],
    ['before first line', 0, 130, 1, 2],
    ['EOF', 170, 130, 170, 170],
  ]) {
    const changed = [...original];
    changed.splice(removeAt, removeCount);
    withSourceFixture(`${original.join('\n')}\n`, `${changed.join('\n')}\n`, (current, workspace) => {
      for (const context of [0, 20]) {
        const diff = execFileSync('git', ['--no-pager', 'diff', '--no-ext-diff', '--no-textconv',
          `--unified=${context}`, current.baseSha, current.headSha, '--', PATH],
        { cwd: workspace, encoding: 'utf8', timeout: 30_000 });
        const match = /^@@ -(\d+)(?:,(\d+))? \+(\d+)(?:,(\d+))? @@/m.exec(diff);
        assert(match, name);
        assert.equal(Number(match[4] ?? 1), context === 0 ? 0 : (removeAt === 0 || name === 'EOF' ? 20 : 40));
        const baseStart = Number(match[1]);
        const baseEnd = baseStart + Number(match[2] ?? 1) - 1;
        const contextStart = name === 'EOF' ? findingStart : findingStart + removeCount;
        const contextEnd = contextStart + findingEnd - findingStart;
        const findings = [{ ...candidate().findings[0], startLine: findingStart, endLine: findingEnd }];
        const range = (revision, start, end) => [
          revision, start, end, readSecuritySource(current, revision, PATH, start, end, workspace),
        ];
        const fragments = (start, end) => {
          const result = [];
          for (let first = start; first <= end; first += 120) result.push(range('base', first, Math.min(end, first + 119)));
          return result;
        };
        const head = range('head', findingStart, findingEnd);
        const validate = ranges => validateTranscript(output(sourceFixtureEvents(current, diff, ranges)), current,
          { ...inspection, headSha: current.headSha }, diff, [PATH], () => diff, findings,
          (revision, path, start, end) => readSecuritySource(current, revision, path, start, end, workspace));
        const complete = [head, ...fragments(baseStart, baseEnd), range('base', contextStart, contextEnd)];
        assert.equal(validate(complete).status, 'SOURCE_PASS', `${name}, context ${context}`);
        // A claimed SOURCE_PASS and genuine surviving source are insufficient.
        assert.throws(() => validate([head, range('base', contextStart, contextEnd)]), /source.*coverage/);
        assert.throws(() => validate([head, ...fragments(baseStart + 1, baseEnd),
          range('base', contextStart, contextEnd)]), /source.*coverage/);
        assert.throws(() => validate(complete.filter(item => item[0] !== 'head')), /source.*coverage/);
        const forged = complete.map(item => [...item]);
        forged[1][3] = forged[1][3].replace('Original line', 'Forged line');
        assert.throws(() => validate(forged), /source.*coverage/);
        if (findingEnd > findingStart) {
          assert.throws(() => validate([range('head', findingStart, findingStart),
            ...complete.slice(1)]), /source.*coverage/);
        }
      }
    });
  }
});

test('real Git deletion after an insertion retains absolute mapping and deleted base fragment proof', () => {
  const original = Array.from({ length: 300 }, (_, index) => `Original line ${index + 1}`);
  const changed = [...original];
  changed.splice(4, 0, 'Inserted first line', 'Inserted second line');
  changed.splice(101, 2);
  withSourceFixture(`${original.join('\n')}\n`, `${changed.join('\n')}\n`, (current, workspace) => {
    const diff = execFileSync('git', ['--no-pager', 'diff', '--no-ext-diff', '--no-textconv', '--unified=0',
      current.baseSha, current.headSha, '--', PATH], { cwd: workspace, encoding: 'utf8', timeout: 30_000 });
    assert.match(diff, /@@ -100,2 \+101,0 @@/);
    assert.equal([...diff.matchAll(/^@@ /gm)].length, 2);
    const findings = [{ ...candidate().findings[0], startLine: 102, endLine: 103 }];
    const ranges = [['head', 102, 102], ['head', 103, 103],
      ['base', 100, 100], ['base', 101, 101], ['base', 102, 103]]
      .map(([revision, start, end]) => [revision, start, end,
        readSecuritySource(current, revision, PATH, start, end, workspace)]);
    const validate = ranges => validateTranscript(output(sourceFixtureEvents(current, diff, ranges)), current,
      { ...inspection, headSha: current.headSha }, diff, [PATH], () => diff, findings,
      (revision, path, start, end) => readSecuritySource(current, revision, path, start, end, workspace));
    assert.equal(validate(ranges).status, 'SOURCE_PASS');
    assert.throws(() => validate(ranges.filter(item => item[1] !== 100)), /source.*coverage/);
    assert.throws(() => validate(ranges.filter(item => item[1] !== 101)), /source.*coverage/);
  });
});

test('real Git deletion anchors use only surviving physical rows, never an empty-file placeholder', () => {
  for (const [baseContent, headContent, deletedStart, deletedEnd] of [
    ['removed\nsurviving', 'surviving', 1, 1],
    ['surviving\nremoved\n', 'surviving\n', 2, 2],
    ['removed\n', '', 1, 1],
  ]) {
    withSourceFixture(baseContent, headContent, (current, workspace) => {
      const diff = execFileSync('git', ['--no-pager', 'diff', '--no-ext-diff', '--no-textconv', '--unified=0',
        current.baseSha, current.headSha, '--', PATH], { cwd: workspace, encoding: 'utf8', timeout: 30_000 });
      const findings = [{ ...candidate().findings[0], startLine: 1, endLine: 1 }];
      const ranges = [['base', 1, 120, readSecuritySource(current, 'base', PATH, 1, 120, workspace)],
        ['head', 1, 120, headContent ? readSecuritySource(current, 'head', PATH, 1, 120, workspace) : '1: ']];
      const validate = ranges => validateTranscript(output(sourceFixtureEvents(current, diff, ranges)), current,
        { ...inspection, headSha: current.headSha }, diff, [PATH], () => diff, findings,
        (revision, path, start, end) => readSecuritySource(current, revision, path, start, end, workspace));
      if (headContent) {
        assert.equal(validate(ranges).status, 'SOURCE_PASS');
        const survivingBase = deletedStart === 1 ? deletedEnd + 1 : 1;
        assert.throws(() => validate([['base', survivingBase, survivingBase,
          readSecuritySource(current, 'base', PATH, survivingBase, survivingBase, workspace)], ranges[1]]),
        /source.*coverage/);
      } else {
        assert.throws(() => validate(ranges), /source.*coverage/);
      }
    });
  }
});

for (const [name, headContent, findingLine, ranges] of [
  ['newline phantom EOF', 'new\n', 2, [['base', 2, 2, '2: '], ['head', 2, 2, '2: ']]],
  ['deleted empty head', '', 1, [['base', 2, 2, '2: '], ['head', 1, 1, '1: ']]],
]) {
  test(`real native helper rejects ${name} finding coverage`, () => {
    withSourceFixture('old\n', headContent, (current, workspace) => {
      const diff = readSecurityDiff(current, [], workspace);
      const events = sourceFixtureEvents(current, diff, ranges);
      const findings = [{ ...candidate().findings[0], startLine: findingLine, endLine: findingLine }];
      assert.throws(() => validateTranscript(output(events), current,
        { ...inspection, headSha: current.headSha }, diff, [PATH],
        paths => readSecurityDiff(current, paths, workspace), findings,
        (revision, path, start, end) => readSecuritySource(current, revision, path, start, end, workspace)),
      /source.*coverage/);
    });
  });
}

test('real native helper preserves blank lines, line endings, EOF clamping, and range limits', () => {
  for (const [content, expected, count] of [
    ['new\n', '1: new', 1],
    ['new', '1: new', 1],
    ['new\r\n', '1: new\r', 1],
    ['new\r\n\r\n', '1: new\r\n2: \r', 2],
    ['\n', '1: ', 1],
    ['\n\n', '1: \n2: ', 2],
    ['new\n\n', '1: new\n2: ', 2],
    ['new\n\nlast', '1: new\n2: \n3: last', 3],
    ['', null, 0],
  ]) {
    withSourceFixture(content, content, (current, workspace) => {
      for (const revision of ['base', 'head']) {
        const read = (start, end) => readSecuritySource(current, revision, PATH, start, end, workspace);
        if (count === 0) {
          assert.throws(() => read(1, 120), /beyond.*EOF/);
        } else {
          assert.equal(read(1, 120), expected);
          assert.equal(read(1, 800), expected);
          assert.equal(read(count, count), expected.split('\n').at(-1));
          assert.throws(() => read(count, 801 + count), /at most 800/);
        }
        assert.throws(() => read(count + 1, count + 1), /beyond.*EOF/);
        assert.throws(() => read(1, 801), /at most 800/);
        assert.throws(() => read(1.5, 2), /immutable base\/head/);
        assert.throws(() => read(2 ** 53, 2 ** 53), /immutable base\/head/);
      }
      assert.throws(() => readSecuritySource(current, 'main', PATH, 1, 2, workspace), /immutable base\/head/);
    });
  }
});

test('real native driver credits only actual EOF-clamped rows and preserves blank-line findings', () => {
  for (const [baseContent, headContent, line] of [['old\n', 'new\n', 1], ['old\n\n', 'new\n\n', 2]]) {
    withSourceFixture(baseContent, headContent, (current, workspace) => {
      const diff = readSecurityDiff(current, [], workspace);
      const ranges = ['base', 'head'].map(revision => [
        revision, 1, 120, readSecuritySource(current, revision, PATH, 1, 120, workspace),
      ]);
      const findings = [{ ...candidate().findings[0], startLine: line, endLine: line }];
      const validate = (events, findings) => validateTranscript(output(events), current,
        { ...inspection, headSha: current.headSha }, diff, [PATH],
        paths => readSecurityDiff(current, paths, workspace), findings,
        (revision, path, start, end) => readSecuritySource(current, revision, path, start, end, workspace));
      assert.equal(validate(sourceFixtureEvents(current, diff, ranges), findings).status, 'SOURCE_PASS');
      assert.throws(() => validate(sourceFixtureEvents(current, diff, ranges),
        [{ ...findings[0], startLine: line + 1, endLine: line + 1 }]), /source.*coverage/);
    });
  }
});

function driverOptions(fixture, events = reviewerEvents(), hooks = {}) {
  let invocation = 0;
  let primaryHome;
  return {
    ...fixture, argv: ['--agent', 'security', '--allow-tool', 'mcpscripts',
      '--allow-tool', 'safeoutputs', '--prompt-file', 'trusted-compiler-prompt.txt'],
    inspect: () => inspection, readDiff: () => DIFF,
    readSource: (scope, revision, path, start, end) => sourceForRange(revision, path, start, end),
    emitPrimary: () => {}, logger: () => {},
    runChild(binary, args, options) {
      assert.equal(binary, fixture.binary);
      assert.equal(options.shell, false);
      assert.equal(options.cwd, fixture.workspace);
      assert.equal(options.timeout, 540_000);
      assert.equal(options.env.COPILOT_HOME, join(options.env.HOME, '.copilot'));
      assert.equal(options.env.XDG_CONFIG_HOME, options.env.HOME);
      assert.equal(options.env.GH_AW_MCP_CONFIG, join(options.env.COPILOT_HOME, 'mcp-config.json'));
      assert(options.env.HOME.startsWith(fixture.privateRoot));
      assert.equal(readFileSync(join(options.env.COPILOT_HOME, 'mcp-config.json'), 'utf8'),
        '{"mcpServers":{"fixture":{}}}');
      assert.equal(args[args.lastIndexOf('--log-dir') + 1], join(options.env.HOME, 'logs'));
      invocation++;
      assert.equal(args[args.lastIndexOf('--agent') + 1], 'security');
      if (invocation === 1) {
        primaryHome = options.env.COPILOT_HOME;
        const accepted = submitSecurityReport(JSON.stringify(hooks.candidate?.() ?? candidate()), scope, fixture.reportPath);
        return { status: 0, stdout: output([
          ...call('mcpscripts-read_security_diff', { baseSha: BASE, headSha: HEAD, diff: DIFF }, { paths_json: '[]' }),
          ...call('mcpscripts-submit_security_report', accepted),
          ...call('safeoutputs-noop', { accepted: true }), terminal(),
        ]) };
      }
      assert.equal(invocation, 2, 'Exactly two sequential fixed process invocations');
      assert.notEqual(options.env.COPILOT_HOME, primaryHome);
      assert(!args.includes('trusted-compiler-prompt.txt'));
      assert(!args.includes('--prompt-file'));
      assert(args.includes('mcpscripts(write_security_repair)'));
      assert(args.includes('mcpscripts(submit_security_report)'));
      hooks.reviewer?.();
      return hooks.result ?? { status: 0, stdout: output(events) };
    },
  };
}

test('completed matching CI with zero or only low warnings still requires one immutable source review', () => {
  for (const variant of ['zero-warnings', 'zero-unread-diff', 'low-only', 'complete', 'reordered-data', 'unread', 'missing-proposal']) {
    withFixture(fixture => {
      const directory = resolve(fixture.scopePath, '..', 'ci-security');
      mkdirSync(directory);
      writeFileSync(resolve(directory, 'identity.json'), JSON.stringify({
        runId: '123', runAttempt: 1, headSha: HEAD,
      }));
      const sarif = {
        version: '2.1.0', runs: [{
          tool: { driver: { name: 'CodeQL', semanticVersion: '2.27.4', rules: [{
            id: 'rust/example', shortDescription: { text: 'Example warning' },
            properties: { 'security-severity': variant === 'low-only' ? '3.0' : '7.5' },
          }] } }, invocations: [{ executionSuccessful: true }],
          results: [{ ruleId: 'rust/example', locations: [{ physicalLocation: {
            artifactLocation: { uri: PATH }, region: { startLine: 1 },
          } }] }],
        }],
      };
      for (const language of ['cpp', 'rust']) {
        mkdirSync(resolve(directory, language));
        const input = structuredClone(sarif);
        if (language === 'cpp' || variant.startsWith('zero-')) input.runs[0].results = [];
        writeFileSync(resolve(directory, language, 'findings.json'), JSON.stringify(collectSarif(input, {
          language, headSha: HEAD, ciRunId: '123', ciRunAttempt: 1,
        })));
      }
      const report = { ...createReportTemplate(scope), summary: 'No independently established finding.',
        summaryMarkdown: `${SUMMARY_MD}\nCI warning: proposed fix; owner or coding agent must decide.\n` };
      const options = driverOptions(fixture, [], { candidate: () => report });
      options.ciSecurityDirectory = directory;
      options.inspect = () => ({
        headSha: HEAD, patch: '', patchSha256: createHash('sha256').update('').digest('hex'), paths: [],
      });
      const primary = options.runChild;
      let invocations = 0;
      options.runChild = (...args) => {
        invocations++;
        const result = primary(...args);
        const page = readWarningPage(directory, scope);
        if (variant.startsWith('zero-') || variant === 'low-only') {
          assert.equal(scope.applicable, true);
          assert.equal(page.total, 0);
          assert.equal(page.counts.low, variant === 'low-only' ? 1 : 0);
          assert.deepEqual(page.analyzers.map(a => [a.language, a.rulesInSarif]), [['cpp', 1], ['rust', 1]]);
        }
        const readResult = variant === 'reordered-data' ? {
          ...page,
          ci: Object.fromEntries(Object.entries(page.ci).reverse()),
          findings: page.findings.map(item => Object.fromEntries(Object.entries(item).reverse())),
        } : page;
        const events = variant === 'unread' ? [] : call('mcpscripts-read_ci_security_findings', readResult);
        if (page.total && variant !== 'missing-proposal') {
          const decisions = JSON.stringify(page.findings.map(item => ({
            id: item.id, decision: 'fix', relatedToPr: 'uncertain',
            reason: 'Confirm ownership at the changed caller before applying a fix.',
            proposal: 'The PR owner or their coding agent should inspect and decide whether to add the guard.',
          })));
          events.push(...call('mcpscripts-propose_ci_warning_decisions',
            proposeWarningDecisions(directory, scope, decisions), { decisions_json: decisions }));
        }
        const transcript = result.stdout.trim().split('\n').map(line => JSON.parse(line))
          .filter(event => variant !== 'zero-unread-diff' || event.data?.toolCallId !== 'mcpscripts-read_security_diff');
        result.stdout = output([...events, ...transcript]);
        return result;
      };
      if (['zero-warnings', 'low-only', 'complete', 'reordered-data'].includes(variant)) {
        assert.equal(runSecurityReviewDriver(options).reviewed, false);
        const finalReport = JSON.parse(readFileSync(fixture.reportPath, 'utf8'));
        const warningBytes = readFileSync(resolve(fixture.reportPath, '..', 'security-ci-warning-dispositions.json'));
        assert.equal(finalReport.ciWarningDispositionsSha256, createHash('sha256').update(warningBytes).digest('hex'));
        if (['zero-warnings', 'low-only'].includes(variant)) assert.deepEqual(JSON.parse(warningBytes).findings, []);
        else assert.equal(JSON.parse(warningBytes).findings[0].decision, 'fix');
        assert.match(JSON.parse(warningBytes).ownerAction, /decides/);
      } else {
        assert.throws(() => runSecurityReviewDriver(options),
          variant === 'zero-unread-diff' ? /complete immutable original diff/ :
            variant === 'unread' ? /must be read/ : /fix-or-ignore proposal/);
        assert.equal(existsSync(resolve(fixture.reportPath, '..', 'security-driver-completion.json')), false);
      }
      assert.equal(invocations, 1, 'source guidance uses one specialist invocation');
    });
  }
});

test('a submitted report and noop cannot authorize publication after driver coverage failure', () => {
  withFixture(fixture => {
    const report = { ...createReportTemplate(scope), summary: 'No repair proposed.', summaryMarkdown: SUMMARY_MD };
    const options = driverOptions(fixture, [], { candidate: () => report });
    const stages = [];
    options.logger = message => stages.push(message);
    const primary = options.runChild;
    options.runChild = (...args) => {
      const result = primary(...args);
      result.stdout = output(result.stdout.trim().split('\n').map(line => JSON.parse(line))
        .filter(event => event.data?.toolCallId !== 'mcpscripts-read_security_diff'));
      return result;
    };
    assert.throws(() => runSecurityReviewDriver(options), /complete immutable original diff/);
    assert.equal(stages.at(-2), '[security-review-driver] stage=diff-coverage');
    assert(stages.at(-1).startsWith('[security-review-driver] diff-coverage-rejected '));
    assert.equal(validateProposal(JSON.parse(readFileSync(fixture.reportPath, 'utf8')), scope).patch.length, 0);
    const completion = join(fixture.reportPath, '..', 'security-driver-completion.json');
    assert.equal(existsSync(completion), false);
    assert.throws(() => execFileSync(process.execPath, [
      fileURLToPath(new URL('../../../skills/pr-security/scripts/security-review.mjs', import.meta.url)),
      'check-driver-completion', '--scope', fixture.scopePath, '--report', fixture.reportPath,
      '--completion', completion,
    ], { encoding: 'utf8', stdio: 'pipe' }));
  });
});

test('successful no-patch driver completion binds the exact report and scope before publication', () => {
  withFixture(fixture => {
    const report = { ...createReportTemplate(scope), summary: 'No repair proposed.', summaryMarkdown: SUMMARY_MD };
    const options = driverOptions(fixture, [], { candidate: () => report });
    options.inspect = () => ({
      headSha: HEAD, patch: '', patchSha256: createHash('sha256').update('').digest('hex'), paths: [],
    });
    assert.equal(runSecurityReviewDriver(options).reviewed, false);
    const completion = join(fixture.reportPath, '..', 'security-driver-completion.json');
    const bytes = readFileSync(fixture.reportPath);
    const binding = JSON.parse(readFileSync(completion, 'utf8'));
    assert.deepEqual(binding, {
      version: 1, headSha: HEAD, scopeSha256: scope.scopeSha256,
      reportSha256: createHash('sha256').update(bytes).digest('hex'),
    });
    const check = () => execFileSync(process.execPath, [
      fileURLToPath(new URL('../../../skills/pr-security/scripts/security-review.mjs', import.meta.url)),
      'check-driver-completion', '--scope', fixture.scopePath, '--report', fixture.reportPath,
      '--completion', completion,
    ], { encoding: 'utf8', stdio: 'pipe' });
    assert.doesNotThrow(check);
    writeFileSync(fixture.reportPath, Buffer.concat([bytes, Buffer.from('\n')]));
    assert.throws(check);
    writeFileSync(fixture.reportPath, bytes);
    for (const extra of [{ headSha: BASE }, { scopeSha256: '0'.repeat(64) }, { version: 2 },
      { reportSha256: '0'.repeat(64) }, { status: 'failed' }]) {
      writeFileSync(completion, JSON.stringify({ ...binding, ...extra }));
      assert.throws(check);
    }
  });
});

test('pending candidates are accepted only at native repair submission, never proposal/final', () => {
  const report = candidate();
  assert.equal(validateCandidate(report, scope).review.status, 'pending');
  assert.throws(() => validateProposal(report, scope), /independent review/);
  assert.throws(() => validateReport(report, scope), /independent review/);
  const approved = { ...report, review: { ...report.review, status: 'source-pass', headSha: HEAD, patchSha256: DIGEST } };
  assert.equal(validateProposal(approved, scope).review.status, 'source-pass');
  assert.equal(validateReport(approved, scope).findings[0].fixDisposition.state, 'proposed');
  assert.throws(() => validateCandidate(approved, scope), /independent review/);
  withFixture(({ reportPath }) => {
    submitSecurityReport(JSON.stringify(report), scope, reportPath);
    assert.throws(() => submitSecurityReport(JSON.stringify(approved), scope, reportPath), /cannot claim trusted/);
    assert.equal(JSON.parse(readFileSync(reportPath)).review.status, 'pending');
  });
});

test('candidate validation still rejects claimed final validation, weak fixes, and pending without a patch', () => {
  const report = candidate();
  report.checks.push({ name: 'wta-tests', status: 'pass', headSha: HEAD, evidence: 'local command: claimed tests' });
  assert.throws(() => validateCandidate(report, scope), /cannot claim/);
  const weak = candidate();
  weak.findings[0].confidence = 'medium';
  assert.throws(() => validateCandidate(weak, scope), /high confidence/);
  const empty = candidate();
  empty.patch = [];
  empty.findings = [];
  assert.throws(() => validateCandidate(empty, scope), /pending independent review/);
});

test('one profile receives only the tools and grants of the trusted phase', () => {
  const argv = ['--agent=arbitrary', '--available-tools', '*', '--excluded-tools', 'view',
    '--allow-tool', 'mcpscripts', '--allow-tool=safeoutputs', '--prompt-file', 'trusted.txt', '--output-format=text'];
  for (const phase of ['guide', 'public-guide', 'repair', 'reviewer']) {
    const args = buildPhaseArguments(argv, phase, 'fixed reviewer prompt');
    assert(!args.includes('*'));
    assert(!args.includes('--agent=arbitrary'));
    for (const name of ['task', 'read_agent', 'write_agent', 'list_agents']) assert(args.includes(name));
    assert(args.includes('shell') && args.includes('write'));
    assert(args.includes('mcpscripts-read_security_diff'));
    assert(args.includes('mcpscripts-read_security_source'));
    assert.equal(args[args.indexOf('--agent') + 1], 'security');
    assert.equal(args.includes('trusted.txt'), phase !== 'reviewer');
    assert.equal(args.includes('fixed reviewer prompt'), phase === 'reviewer');
    const grants = args.flatMap((flag, i) => flag === '--allow-tool' ? [args[i + 1]] : []);
    assert(!grants.includes('mcpscripts') && !grants.includes('safeoutputs'));
    assert.equal(grants.includes('mcpscripts(write_security_repair)'), phase === 'repair');
    assert.equal(grants.includes('safeoutputs(noop)'), phase !== 'reviewer');
    assert.equal(grants.includes('safeoutputs(complete_security_report)'), phase === 'public-guide');
    const tools = args.slice(args.indexOf('--available-tools') + 1, args.indexOf('--deny-tool'));
    assert.equal(tools.includes('mcpscripts-inspect_security_repair'), ['repair', 'reviewer'].includes(phase));
    assert.equal(tools.includes('mcpscripts-write_security_repair'), phase === 'repair');
    assert.equal(tools.includes('mcpscripts-submit_security_report'), phase !== 'reviewer');
    assert.equal(tools.includes('safeoutputs-noop'), phase !== 'reviewer');
    assert.equal(tools.includes('safeoutputs-complete_security_report'), phase === 'public-guide');
    assert(!tools.some(name => name.includes('push')));
  }
  for (const option of ['--resume', '--session-id=old', '--continue', '--allow-all-tools', '--yolo']) {
    assert.throws(() => buildPhaseArguments([option], 'guide'), /cannot resume/);
  }
  assert.throws(() => buildPhaseArguments([], 'unknown'), /unknown invocation phase/);
});

test('a reused primary session cannot approve its own proposal', () => {
  withFixture(fixture => {
    const events = reviewerEvents();
    events.at(-1).sessionId = terminal().sessionId;
    assert.throws(() => runSecurityReviewDriver(driverOptions(fixture, events)), /fresh session/);
    assert.equal(JSON.parse(readFileSync(fixture.reportPath)).review.status, 'pending');
    assert(!existsSync(join(dirname(fixture.reportPath), 'security-driver-completion.json')));
  });
});

test('guide cannot complete after a repair tool call, even if the CLI rejected it', () => {
  withFixture(fixture => {
    const guide = buildScope(BASE, HEAD, 17, 'same-repo', `M\0${PATH}\0`, BASE, 'guide');
    writeFileSync(fixture.scopePath, JSON.stringify(guide));
    const options = driverOptions(fixture);
    options.runChild = (_, args) => {
      assert(!args.includes('mcpscripts-write_security_repair'));
      return { status: 0, stdout: output([
        ...call('mcpscripts-write_security_repair', {}, {}, false), terminal(),
      ]) };
    };
    assert.throws(() => runSecurityReviewDriver(options), /unknown, recursive, or replayed tool/);
    assert(!existsSync(join(dirname(fixture.reportPath), 'security-driver-completion.json')));
  });
});

test('hosted guidance worker installs and invokes the protected metadata-only driver', () => {
  for (const name of ['ghaw-pr-security']) {
    const workflow = readFileSync(new URL(`../../../workflows/${name}.md`, import.meta.url), 'utf8');
    assert(workflow.includes('command: \'exec node "${RUNNER_TEMP}/gh-aw/security-review-native/security-review-driver.mjs"'));
    assert(workflow.includes('install_copilot_cli.sh" 1.0.90'));
    assert(workflow.includes('max-retries: 0'));
    assert(workflow.includes('watchdog-timeout: 600'));
    assert(workflow.includes('git show "$TRUSTED_SHA:.github/scripts/ghaw-pr-security/security-review-driver.mjs"'));
    assert(workflow.includes('cp "$trusted_validator" "$driver_dir/security-review.mjs"'));
  }
});

test('deterministic fake children prove sequential fixed routing, exact native evidence, and proposal stamping', () => {
  withFixture(fixture => {
    const result = runSecurityReviewDriver(driverOptions(fixture));
    assert.equal(result.reviewed, true);
    assert.equal(result.patchSha256, DIGEST);
    assert.equal(readFileSync(join(fixture.reportPath, '..', 'security-repair.source-pass.patch'), 'utf8'), PATCH);
    const report = JSON.parse(readFileSync(fixture.reportPath));
    assert.equal(validateProposal(report, scope).review.status, 'source-pass');
    const final = validateReport(report, scope);
    assert.equal(final.review.status, 'source-pass');
    assert.equal(final.findings[0].fixDisposition.state, 'proposed');
    assert.equal(final.summaryMarkdown, PROPOSAL_MD, 'independent source approval preserves agent-authored Markdown verbatim');
    assert.match(final.review.evidence, /tests have not run/i);
    assert.equal(report.findings[0].fixDisposition.state, 'proposed');
    assert(!report.checks.some(check => check.name === 'wta-tests' && check.status === 'pass'));
    assert(!report.checks.some(check => check.name !== 'deterministic-scope' && check.status === 'pass'));
    assert.doesNotThrow(() => execFileSync(process.execPath, [
      fileURLToPath(new URL('../../../skills/pr-security/scripts/security-review.mjs', import.meta.url)),
      'check-driver-completion', '--scope', fixture.scopePath, '--report', fixture.reportPath,
      '--completion', join(fixture.reportPath, '..', 'security-driver-completion.json'),
    ], { encoding: 'utf8', stdio: 'pipe' }));
  });
});

test('retained approval patch collision rejects proposal stamping without replacing evidence', () => {
  withFixture(fixture => {
    const patchPath = join(fixture.reportPath, '..', 'security-repair.source-pass.patch');
    writeFileSync(patchPath, 'preserved prior evidence');
    assert.throws(() => runSecurityReviewDriver(driverOptions(fixture)), /EEXIST/);
    assert.equal(readFileSync(patchPath, 'utf8'), 'preserved prior evidence');
    assert.equal(JSON.parse(readFileSync(fixture.reportPath, 'utf8')).review.status, 'pending');
  });
});

test('fixed reviewer prompt requires native production ownership proof and rejects test-only or ambiguous repairs', () => {
  withFixture(fixture => {
    const options = driverOptions(fixture);
    const runChild = options.runChild;
    options.runChild = (binary, args, settings) => {
      if (args.includes('--prompt')) {
        const prompt = args[args.lastIndexOf('--prompt') + 1];
        for (const requirement of [
          'Every proposed replacement must change production runtime code.',
          'Reject test-only repairs, including inline #[cfg(test)] code.',
          'native base/head source reads of enclosing cfg/cfg_attr attributes and parent module declarations',
          'including external #[path] modules',
          'read beyond requiredNativeRanges as needed',
          'Missing or ambiguous production ownership requires FAIL.',
          'Untouched original PR test changes and unrelated inline tests',
          'Rust conditional ownership is your semantic source-review gate',
          'one separable dedicated commit per problem',
          'Approval is source-only',
        ]) assert(prompt.includes(requirement), requirement);
      }
      return runChild(binary, args, settings);
    };
    assert.equal(runSecurityReviewDriver(options).reviewed, true);
  });
  const skill = readFileSync(new URL('../../../skills/pr-security/SKILL.md', import.meta.url), 'utf8').replace(/\s+/g, ' ');
  assert(skill.includes('Missing or ambiguous production ownership leaves the finding `blocked`'));
  assert(skill.includes('semantic source-review gate, not deterministic Rust conditional parsing'));
});

for (const reason of ['Inline cfg(test) replacement is test-only.', 'Production ownership is ambiguous; parent module proof is missing.']) {
  test(`ownership rejection cannot stamp a proposal: ${reason}`, () => {
    withFixture(fixture => {
      const events = reviewerEvents();
      events.find(event => event.type === 'assistant.message').data.content = JSON.stringify({
        status: 'FAIL', headSha: HEAD, patchSha256: DIGEST, evidence: reason,
      });
      assert.throws(() => runSecurityReviewDriver(driverOptions(fixture, events)), /rejection/);
      const report = JSON.parse(readFileSync(fixture.reportPath, 'utf8'));
      assert.equal(report.review.status, 'pending');
      assert.throws(() => validateProposal(report, scope), /independent review/);
    });
  });
}

test('fixed transition diagnostics precede each bounded child without exposing model content', () => {
  withFixture(fixture => {
    const options = driverOptions(fixture);
    const observed = [];
    const runChild = options.runChild;
    options.logger = message => observed.push(message);
    options.runChild = (...args) => {
      assert.equal(args[2].timeout, 540_000);
      observed.push('child-start');
      return runChild(...args);
    };
    assert.equal(runSecurityReviewDriver(options).reviewed, true);
    assert.deepEqual(observed.filter(message => message === 'child-start' || message.includes('starting ')), [
      '[security-review-driver] starting primary', 'child-start',
      '[security-review-driver] starting fixed independent reviewer', 'child-start',
    ]);
    const digests = observed.filter(message => message.includes('output bytes='));
    assert.equal(digests.length, 2);
    assert(digests.every(message => /^\[security-review-driver\] (primary|reviewer) output bytes=\d+ sha256=[0-9a-f]{64}$/.test(message)));
  });
  withFixture(fixture => {
    const options = driverOptions(fixture);
    options.timeout = 540_001;
    options.runChild = () => assert.fail('Over-bound timeout must reject before launch');
    assert.throws(() => runSecurityReviewDriver(options), /phase timeout exceeds trusted bound/);
  });
});

const PRIVATE_INPUT = 'DUMMY_PRIVATE_INPUT_SENTINEL';
for (const { changeProtectedInput, stdout, stage, reason, rejection } of [
  { changeProtectedInput: true, stdout: PRIVATE_INPUT, stage: 'protected-inputs',
    reason: 'baseline-verification-failed', rejection: /protected guidance changed/ },
  { stdout: `{"data":"${PRIVATE_INPUT}"`, stage: 'primary-transcript',
    reason: 'malformed-jsonl', rejection: /malformed JSONL event/ },
  { stdout: output([{ ...terminal(), sessionId: PRIVATE_INPUT, exitCode: 1 }]), stage: 'primary-transcript',
    reason: 'invalid-terminal-result', rejection: /missing successful terminal CLI result/ },
  { stdout: output([...call(PRIVATE_INPUT, { content: PRIVATE_INPUT }), terminal()]), stage: 'primary-transcript',
    reason: 'invalid-tool-invocation', rejection: /unknown, recursive, or replayed tool invocation/ },
]) {
  test(`early verification logs ${reason} without exposing private inputs or completing the review`, () => {
    withFixture(fixture => {
      const options = driverOptions(fixture);
      const diagnostics = [];
      options.logger = message => diagnostics.push(message);
      options.runChild = () => {
        if (changeProtectedInput) writeFileSync(join(fixture.workspace, 'AGENTS.md'), PRIVATE_INPUT);
        return { status: 0, stdout, stderr: PRIVATE_INPUT };
      };
      options.emitPrimary = () => assert.fail('Rejected input must not emit a review');
      const originalReport = readFileSync(fixture.reportPath, 'utf8');
      assert.throws(() => runSecurityReviewDriver(options), rejection);
      assert.deepEqual(diagnostics.slice(diagnostics.indexOf('[security-review-driver] stage=protected-inputs')), [
        '[security-review-driver] stage=protected-inputs',
        ...(stage === 'primary-transcript' ? ['[security-review-driver] stage=primary-transcript'] : []),
        `[security-review-driver] stage=${stage} reason=${reason}`,
      ]);
      assert(!diagnostics.join('\n').includes(PRIVATE_INPUT));
      assert(!diagnostics.join('\n').includes(fixture.workspace));
      assert.equal(readFileSync(fixture.reportPath, 'utf8'), originalReport);
      assert(!existsSync(resolve(dirname(fixture.reportPath), 'security-driver-completion.json')));
      assert(!existsSync(resolve(dirname(fixture.reportPath), '..', 'sandbox', 'agent', 'logs', 'events.jsonl')));
    });
  });
}

for (const tool of ['task', 'bash', 'powershell', 'mcpscripts-write_security_repair',
  'mcpscripts-submit_security_report', 'safeoutputs-noop']) {
  test(`reviewer rejects ${tool} even if a child claims it succeeded`, () => {
    const events = reviewerEvents();
    events.splice(0, 0, ...call(tool, { accepted: true }));
    assert.throws(() => validateReviewerTranscript(output(events), scope, inspection, DIFF, [PATH]), /unknown/);
  });
}

for (const missing of ['mcpscripts-read_security_diff', 'mcpscripts-read_security_source', 'mcpscripts-inspect_security_repair']) {
  test(`reviewer requires successful native ${missing} evidence`, () => {
    const events = reviewerEvents().filter(event =>
      !(event.type === 'tool.execution_start' && event.data.toolName === missing) &&
      !(event.type === 'tool.execution_complete' &&
        [missing, ...(missing === 'mcpscripts-read_security_source' ? ['head-source'] : [])].includes(event.data.toolCallId)));
    // The head read has its own correlation ID.
    const cleaned = missing === 'mcpscripts-read_security_source'
      ? events.filter(event => event.data?.toolCallId !== 'head-source') : events;
    assert.throws(() => validateReviewerTranscript(output(cleaned), scope, inspection, DIFF, [PATH]));
  });
}

test('JSONL rejects malformed, truncated, duplicate, failed-terminal, and uncorrelated evidence', () => {
  assert.throws(() => parseTranscript('SOURCE_PASS', []), /malformed/);
  assert.throws(() => parseTranscript(output(reviewerEvents().slice(0, -1)), []));
  assert.throws(() => parseTranscript(output([{ ...terminal(), exitCode: 1 }]), []), /terminal/);
  assert.throws(() => parseTranscript(output([...call('view', {}), ...call('view', {}), terminal()]), ['view']), /replayed/);
  assert.throws(() => parseTranscript(output([{ type: 'tool.execution_complete', data: { toolCallId: 'missing', success: true } }, terminal()]), []), /uncorrelated/);
  assert.throws(() => parseTranscript('x'.repeat(16 * 1024 * 1024 + 1), []), /output limit/);
});

test('native patch/diff mismatches and prose-only or wrong-identity SOURCE_PASS cannot pass', () => {
  for (const mutate of [
    events => { events[1].data.result.content = JSON.stringify({ baseSha: BASE, headSha: HEAD, diff: 'Summary only' }); },
    events => { events[7].data.result.content = JSON.stringify({ ...inspection, patch: 'Copied summary' }); },
    events => { events[3].data.result.content = 'Output too large to read at once. Saved to: caller-path'; },
    events => { events[2].data.arguments.end_line = 800; },
    events => { events[8].data.content = 'SOURCE_PASS'; },
    events => { events[8].data.content = `\`\`\`json\n${events[8].data.content}\n\`\`\``; },
    events => { const response = JSON.parse(events[8].data.content); response.headSha = BASE; events[8].data.content = JSON.stringify(response); },
    events => { const response = JSON.parse(events[8].data.content); response.status = 'FAIL'; events[8].data.content = JSON.stringify(response); },
    events => { events[1].data.success = false; },
  ]) {
    const events = reviewerEvents();
    mutate(events);
    assert.throws(() => validateReviewerTranscript(output(events), scope, inspection, DIFF, [PATH]));
  }
});

test('bounded native diff groups must cover every immutable changed file, not just the repaired path', () => {
  const other = 'tools/wta/src/other.rs';
  const current = buildScope(BASE, HEAD, 17, 'same-repo', `M\0${PATH}\0M\0${other}\0`, BASE, 'repair');
  const events = reviewerEvents();
  events[0].data.arguments.paths_json = JSON.stringify([PATH]);
  const expected = paths => paths.includes(other) ? 'Second complete native diff.' : DIFF;
  assert.throws(() => validateReviewerTranscript(output(events), current, inspection, 'Full two-file diff.',
    [PATH], expected), /complete immutable/);
  const second = call('mcpscripts-read_security_diff', { baseSha: BASE, headSha: HEAD, diff: expected([other]) },
    { paths_json: JSON.stringify([other]) }).map(event => ({
    ...event, data: { ...event.data, toolCallId: 'other-diff' },
  }));
  events.splice(2, 0, ...second);
  assert.equal(validateReviewerTranscript(output(events), current, inspection, 'Full two-file diff.',
    [PATH], expected).status, 'SOURCE_PASS');
});

test('complete native diff coverage rejects missing, partial, forged, failed and truncated reads', () => {
  const other = 'tools/wta/src/other.rs';
  const current = buildScope(BASE, HEAD, 17, 'fork', `M\0${PATH}\0M\0${other}\0`, BASE, 'guide');
  const expected = paths => paths.length === 0 ? 'whole' : paths.join('\n');
  const reads = (paths = [], data = {}, success = true) => call('mcpscripts-read_security_diff',
    { baseSha: BASE, headSha: HEAD, diff: expected(paths), ...data }, { paths_json: JSON.stringify(paths) }, success);
  const validate = events => validateCompleteDiffCoverage(
    parseTranscript(output([...events, terminal()]), ['view', 'mcpscripts-read_security_diff']).calls, current, expected);
  for (const events of [
    [], call('view', { content: 'whole' }), reads([PATH]),
    reads([], { baseSha: HEAD }), reads([], { headSha: BASE }),
    reads([], { diff: 'altered' }), reads([], { diff: 'Output truncated' }),
    reads([], { baseSha: undefined, headSha: undefined }), reads([], {}, false),
    reads(['tools/wta/src-unrelated']),
  ]) assert.throws(() => validate(events), /complete immutable/);
  validate(reads());
  validate(reads(['tools/wta/src']));
  const second = reads([other]).map(event => ({ ...event, data: { ...event.data, toolCallId: 'second' } }));
  validate([...reads([PATH]), ...second]);
  const duplicate = reads([PATH]).map(event => ({ ...event, data: { ...event.data, toolCallId: 'duplicate' } }));
  assert.throws(() => validate([...reads([PATH]), ...duplicate]), /complete immutable/);
  validate([...reads([PATH]), ...duplicate, ...second]);
});

test('rename coverage requires both endpoints and empty scopes still require one complete native read', () => {
  const oldPath = 'tools/wta/src/old.rs';
  const renamed = buildScope(BASE, HEAD, 17, 'fork', `R100\0${oldPath}\0${PATH}\0`, BASE, 'guide');
  const empty = buildScope(BASE, HEAD, 17, 'fork', '', BASE, 'guide');
  const validate = (current, paths) => validateCompleteDiffCoverage(
    parseTranscript(output([...call('mcpscripts-read_security_diff',
      { baseSha: BASE, headSha: HEAD, diff: paths.join('\n') }, { paths_json: JSON.stringify(paths) }), terminal()]),
    ['mcpscripts-read_security_diff']).calls, current, selected => selected.join('\n'));
  for (const paths of [[PATH], [oldPath]]) assert.throws(() => validate(renamed, paths), /complete immutable/);
  for (const paths of [[], [oldPath, PATH], ['tools/wta/src']]) validate(renamed, paths);
  const separateReads = parseTranscript(output([
    ...call('mcpscripts-read_security_diff', { baseSha: BASE, headSha: HEAD, diff: oldPath },
      { paths_json: JSON.stringify([oldPath]) }, true, 'rename-old'),
    ...call('mcpscripts-read_security_diff', { baseSha: BASE, headSha: HEAD, diff: PATH },
      { paths_json: JSON.stringify([PATH]) }, true, 'rename-new'),
    terminal(),
  ]), ['mcpscripts-read_security_diff']).calls;
  assert.doesNotThrow(() => validateCompleteDiffCoverage(separateReads, renamed, selected => selected.join('\n')));
  validate(empty, []);
  assert.throws(() => validateCompleteDiffCoverage([], empty, () => ''), /complete immutable/);
  assert.throws(() => validateCompleteDiffCoverage(
    [{ toolName: 'mcpscripts-read_security_diff', result: { content: JSON.stringify({
      baseSha: BASE, headSha: HEAD, diff: 'truncated',
    }) } }], empty, () => ''), /complete immutable/);
});

test('diff coverage failure metadata distinguishes rejections without exposing untrusted bytes', () => {
  const secret = 'PRIVATE_SOURCE_SENTINEL';
  const current = buildScope(BASE, HEAD, 17, 'fork', `M\0${secret}.rs\0`, BASE, 'guide');
  const read = (data, args = {}) => ({ toolName: 'mcpscripts-read_security_diff',
    arguments: args, result: nativeResponse(diffReceipt(data)) });
  const valid = { baseSha: BASE, headSha: HEAD, diff: secret };
  const logs = [];
  assert.throws(() => validateCompleteDiffCoverage([
    { toolName: 'view', result: { content: secret } },
    { ...read(valid), result: { content: secret } },
    read({ ...valid, headSha: secret }),
    read(valid, { paths_json: secret }),
    read(valid, { paths_json: '{}' }),
    read(valid, { paths_json: JSON.stringify(Array(21).fill(secret)) }),
    read(valid, { paths_json: '["../PRIVATE_SOURCE_SENTINEL"]' }),
    read(valid, { paths_json: '["reader-error"]' }),
    read({ ...valid, diff: 'truncated' }),
  ], current, paths => {
    if (paths.includes('reader-error')) throw new Error(secret);
    return 'complete immutable bytes';
  }, line => logs.push(line)), /complete immutable/);
  assert.equal(logs.length, 1);
  assert(!logs[0].includes(secret));
  assert(!logs[0].includes(BASE));
  assert(!logs[0].includes('truncated'));
  const metadata = JSON.parse(logs[0].split('diff-coverage-rejected ')[1]);
  assert.deepEqual(metadata, {
    successfulDiffToolCompletions: 8, completeReads: 0,
    rejected: { unreadableResults: 1, identityMismatches: 1, invalidSelections: 4, diffReadErrors: 1, contentMismatches: 1 },
    requiredEndpoints: 1, coveredEndpoints: 0,
    missingEndpoints: [{ file: 1, endpoint: 'path' }], omittedEndpoints: 0,
  });
});

test('diff coverage failure metadata caps ordinal gaps and preserves rename and empty-scope semantics', () => {
  const current = buildScope(BASE, HEAD, 17, 'fork',
    `R100\0old.rs\0new.rs\0${Array.from({ length: 100 }, (_, i) => `M\0file-${i}.rs\0`).join('')}`, BASE, 'guide');
  const logs = [];
  const validate = (calls, scope = current) => validateCompleteDiffCoverage(calls, scope,
    paths => paths.join('\n'), line => logs.push(line));
  const read = paths => ({ toolName: 'mcpscripts-read_security_diff',
    arguments: { paths_json: JSON.stringify(paths) },
    result: nativeResponse(diffReceipt({ baseSha: BASE, headSha: HEAD, diff: paths.join('\n') })) });
  assert.throws(() => validate([read(['new.rs'])]), /complete immutable/);
  let metadata = JSON.parse(logs.pop().split('diff-coverage-rejected ')[1]);
  assert.equal(metadata.successfulDiffToolCompletions, 1);
  assert.equal(metadata.completeReads, 1);
  assert.equal(metadata.requiredEndpoints, 102);
  assert.equal(metadata.coveredEndpoints, 1);
  assert.equal(metadata.missingEndpoints.length, 20);
  assert.deepEqual(metadata.missingEndpoints[0], { file: 1, endpoint: 'oldPath' });
  assert.equal(metadata.omittedEndpoints, 81);
  assert(Buffer.byteLength(JSON.stringify(metadata)) < 2048);
  // A later complete read still accepts the same scope without failure logging.
  validate([read(['new.rs']), read([])]);
  assert.deepEqual(logs, []);
  const empty = buildScope(BASE, HEAD, 17, 'fork', '', BASE, 'guide');
  assert.throws(() => validate([], empty), /complete immutable/);
  metadata = JSON.parse(logs.pop().split('diff-coverage-rejected ')[1]);
  assert.equal(metadata.requiredEndpoints, 0);
  assert.equal(metadata.completeReads, 0);
  assert.deepEqual(metadata.missingEndpoints, []);
  validate([read([])], empty);
  assert.deepEqual(logs, []);
});

test('reviewer diff coverage rejection uses the same bounded diagnostic logger', () => {
  const logs = [];
  assert.throws(() => validateTranscript(output([terminal()]), scope, inspection, DIFF,
    [PATH], () => DIFF, [], () => '', line => logs.push(line)), /complete immutable/);
  assert.equal(logs.length, 1);
  assert(logs[0].startsWith('[security-review-driver] diff-coverage-rejected '));
});

test('primary guide and repair no-patch coverage is enforced before accepting or emitting reports', () => {
  for (const mode of ['guide', 'repair']) {
    for (const complete of [false, true]) {
      withFixture(fixture => {
        const current = buildScope(BASE, HEAD, 17, mode === 'guide' ? 'fork' : 'same-repo',
          `M\0${PATH}\0`, BASE, mode);
        writeFileSync(fixture.scopePath, JSON.stringify(current));
        const options = driverOptions(fixture);
        const logs = [];
        options.logger = line => logs.push(line);
        let emitted = false;
        options.emitPrimary = () => { emitted = true; };
        options.inspect = () => ({ headSha: HEAD, patch: '', paths: [],
          patchSha256: createHash('sha256').update('').digest('hex') });
        options.runChild = (_, args) => {
          assert.equal(args.includes('mcpscripts-write_security_repair'), mode === 'repair');
          const accepted = submitSecurityReport(JSON.stringify({
            ...createReportTemplate(current), summary: 'No findings after review.', summaryMarkdown: SUMMARY_MD,
          }), current, fixture.reportPath);
          return { status: 0, stdout: output([
            ...(complete ? call('mcpscripts-read_security_diff',
              { baseSha: BASE, headSha: HEAD, diff: DIFF }, { paths_json: '[]' }) : []),
            ...call('mcpscripts-submit_security_report', accepted),
            ...call('safeoutputs-noop', { accepted: true }), terminal(),
          ]) };
        };
        if (complete) assert.equal(runSecurityReviewDriver(options).reviewed, false);
        else assert.throws(() => runSecurityReviewDriver(options), /complete immutable/);
        assert.equal(emitted, complete);
        assert.equal(logs.filter(line => line.includes('diff-coverage-rejected ')).length, complete ? 0 : 1);
        assert.equal(existsSync(resolve(dirname(fixture.reportPath), 'security-driver-completion.json')), complete);
      });
    }
  }
});

test('unknown native server identity and hidden subsidiary-agent events cannot forge provenance', () => {
  const events = reviewerEvents();
  events[0].data.mcpServerName = 'arbitrary';
  assert.throws(() => validateReviewerTranscript(output(events), scope, inspection, DIFF, [PATH]), /identity mismatch/);
  const hidden = reviewerEvents();
  hidden.splice(0, 0, { type: 'subagent.started', data: {} });
  assert.throws(() => validateReviewerTranscript(output(hidden), scope, inspection, DIFF, [PATH]), /subsidiary/);
  const commentary = reviewerEvents();
  commentary[8].data.phase = 'commentary';
  assert.throws(() => validateReviewerTranscript(output(commentary), scope, inspection, DIFF, [PATH]), /strict JSON final/);
});

test('reviewer final root JSON supports omitted optional phase and toolRequests independently of provider', () => {
  for (const fields of [['phase'], ['toolRequests'], ['phase', 'toolRequests']]) {
    const events = reviewerEvents();
    for (const field of fields) delete events[8].data[field];
    assert.equal(validateReviewerTranscript(output(events), scope, inspection, DIFF, [PATH]).status, 'SOURCE_PASS');
  }
});

test('nonfinal, nonroot, contradictory, and superseded reviewer messages cannot authorize approval', () => {
  for (const mutate of [
    events => { events[8].data.phase = 'commentary'; },
    events => { events[8].data.toolRequests = [{ name: 'view', arguments: {} }]; },
    events => { events[8].data.toolRequests = null; },
    events => { events[8].data.parentToolCallId = 'subsidiary-agent-call'; },
    events => { events[8].parentToolCallId = 'subsidiary-agent-call'; },
    events => { events[8].sessionId = 'other-session'; },
    events => { events[8].data.sessionId = 'other-session'; },
    events => { events.splice(9, 0, ...call('view', { content: 'Later activity.' })); },
    events => { events.splice(9, 0, { type: 'assistant.message', data: {
      content: 'Later commentary.', phase: 'commentary',
    } }); },
    events => { events.splice(9, 0, { type: 'assistant.message', data: {
      content: '', toolRequests: [{ name: 'view' }],
    } }); },
  ]) {
    const events = reviewerEvents();
    mutate(events);
    assert.throws(() => validateReviewerTranscript(output(events), scope, inspection, DIFF, [PATH]));
  }
});

test('native reviewer evidence accepts exactly 500 characters and rejects 501 before stamping', () => {
  for (const length of [500, 501]) {
    const events = reviewerEvents();
    const response = JSON.parse(events[8].data.content);
    response.evidence = 'x'.repeat(length);
    events[8].data.content = JSON.stringify(response);
    if (length === 500) {
      assert.equal(validateReviewerTranscript(output(events), scope, inspection, DIFF, [PATH]).evidence.length, 500);
      withFixture(fixture => {
        assert.equal(runSecurityReviewDriver(driverOptions(fixture, events)).reviewed, true);
        assert.equal(JSON.parse(readFileSync(fixture.reportPath)).review.evidence.length, 500);
      });
    } else {
      assert.throws(() => validateReviewerTranscript(output(events), scope, inspection, DIFF, [PATH]),
        /at most 500 characters/);
      withFixture(fixture => {
        const options = driverOptions(fixture, events);
        let pendingBytes;
        const runChild = options.runChild;
        options.runChild = (...args) => {
          if (args[1].includes('--prompt')) {
            pendingBytes = readFileSync(fixture.reportPath, 'utf8');
            assert(args[1].at(-1).includes('evidence at most 400 characters'));
          }
          return runChild(...args);
        };
        assert.throws(() => runSecurityReviewDriver(options), /at most 500 characters/);
        assert.equal(readFileSync(fixture.reportPath, 'utf8'), pendingBytes);
        assert.equal(JSON.parse(pendingBytes).review.status, 'pending');
      });
    }
  }
});

test('reviewer timeout, process failure, rejected evidence, and report/patch races leave pending artifacts', () => {
  for (const hooks of [
    { result: { status: null, signal: 'SIGKILL', error: new Error('bounded timeout'), stdout: '' } },
    { result: { status: 1, stdout: '' } },
    { result: { status: 0, stdout: output([terminal()]) } },
  ]) {
    withFixture(fixture => {
      assert.throws(() => runSecurityReviewDriver(driverOptions(fixture, reviewerEvents(), hooks)));
      assert.equal(JSON.parse(readFileSync(fixture.reportPath)).review.status, 'pending');
    });
  }
  withFixture(fixture => {
    const options = driverOptions(fixture, reviewerEvents(), {
      reviewer: () => writeFileSync(fixture.reportPath, JSON.stringify({ ...candidate(), summary: 'Changed report.' })),
    });
    assert.throws(() => runSecurityReviewDriver(options), /changed during/);
    assert.equal(JSON.parse(readFileSync(fixture.reportPath)).review.status, 'pending');
  });
  withFixture(fixture => {
    let count = 0;
    const options = driverOptions(fixture);
    options.inspect = () => count++ ? { ...inspection, patch: `${PATCH}changed` } : inspection;
    assert.throws(() => runSecurityReviewDriver(options), /changed during/);
    assert.equal(JSON.parse(readFileSync(fixture.reportPath)).review.status, 'pending');
  });
});

test('unpatched report runs only primary and never requires or invents independent approval', () => {
  withFixture(fixture => {
    const options = driverOptions(fixture, [], { candidate: () => ({
      ...createReportTemplate(scope), summary: 'No safe repair is proposed.', summaryMarkdown: SUMMARY_MD,
    }) });
    options.inspect = () => ({ headSha: HEAD, patch: '', patchSha256: createHash('sha256').update('').digest('hex'), paths: [] });
    assert.equal(runSecurityReviewDriver(options).reviewed, false);
    assert.equal(JSON.parse(readFileSync(fixture.reportPath)).review.status, 'not-required');
  });
});

test('same-repository C++ no-patch guidance emits accepted authored Markdown without launching a reviewer', () => {
  withFixture(fixture => {
    const path = 'src/cascadia/TerminalApp/TerminalPage.cpp';
    const current = buildScope(BASE, HEAD, 17, 'same-repo', `M\0${path}\0`, BASE, 'repair', [{
      path, headLineCount: 1, baseMode: '100644', headMode: '100644', baseType: 'blob', headType: 'blob',
      hunks: [{ baseStart: 1, baseCount: 1, headStart: 1, headCount: 1 }],
    }]);
    writeFileSync(fixture.scopePath, JSON.stringify(current));
    const guidance = { ...createReportTemplate(current), summary: 'C++ review guidance without an automatic repair.', summaryMarkdown: SUMMARY_MD };
    const diff = `diff --git a/${path} b/${path}\n@@ -1 +1 @@\n-old\n+changed\n`;
    const options = driverOptions(fixture);
    options.inspect = () => ({ headSha: HEAD, patch: '', patchSha256: createHash('sha256').update('').digest('hex'), paths: [] });
    options.readDiff = () => diff;
    let launches = 0;
    let acceptedTranscript;
    let emitted;
    options.emitPrimary = value => { emitted = value; };
    options.runChild = (binary, args) => {
      assert.equal(++launches, 1, 'no independent repair reviewer is needed for unpatched C++ guidance');
      assert.equal(args[args.lastIndexOf('--agent') + 1], 'security');
      const accepted = submitSecurityReport(JSON.stringify(guidance), current, fixture.reportPath);
      acceptedTranscript = output([
        ...call('mcpscripts-read_security_diff', { baseSha: BASE, headSha: HEAD, diff }, { paths_json: '[]' }),
        ...call('mcpscripts-submit_security_report', accepted),
        ...call('safeoutputs-noop', { accepted: true }), terminal(),
      ]);
      return { status: 0, stdout: acceptedTranscript };
    };
    const result = runSecurityReviewDriver(options);
    assert.equal(result.reviewed, false);
    assert.equal(launches, 1);
    const projected = JSON.parse(JSON.parse(emitted.trim().split('\n')[0]).data.content);
    assert.equal(projected.summary, guidance.summary);
    assert.equal(projected.reviewStatus, 'not-required');
    assert(!emitted.includes(diff), 'accepted source-bearing transcript remains private');
    const saved = JSON.parse(readFileSync(fixture.reportPath, 'utf8'));
    assert.equal(saved.summaryMarkdown, SUMMARY_MD);
    assert.equal(saved.review.status, 'not-required');
    assert.deepEqual(saved.patch, []);
  });
});

function withRestoredGuidance(repair, run) {
  return withFixture(fixture => {
    const { workspace } = fixture;
    const git = (...args) => execFileSync('git', ['--no-pager', ...args],
      { cwd: workspace, encoding: 'utf8', timeout: 30_000, stdio: ['ignore', 'pipe', 'pipe'] }).trim();
    git('config', 'core.autocrlf', 'false');
    git('config', 'user.name', 'Fixture');
    git('config', 'user.email', 'fixture@example.invalid');
    const put = (path, bytes) => {
      const target = resolve(workspace, path);
      mkdirSync(resolve(target, '..'), { recursive: true });
      writeFileSync(target, bytes);
    };
    const path = repair ? PATH : 'src/cascadia/TerminalApp/TerminalPage.cpp';
    put(path, 'Original source.\nContext.\n');
    put('.github/guidance.md', 'Trusted original guidance.\n');
    put('.agents/retired.md', 'Retired guidance.\n');
    put('AGENTS.md', 'Trusted root guidance.\n');
    git('add', '.'); git('commit', '--quiet', '-m', 'Base');
    const base = git('rev-parse', 'HEAD');
    put(path, 'Changed source.\nContext.\n');
    if (!repair) {
      put('.github/guidance.md', 'Untrusted PR guidance.\n');
      put('.github/pr-only.md', 'Untrusted added guidance.\n');
      put('.mcp.json', '{}\n');
      rmSync(resolve(workspace, 'AGENTS.md'));
    }
    git('add', '.'); git('commit', '--quiet', '-m', 'Head');
    const head = git('rev-parse', 'HEAD');
    git('checkout', '--quiet', base);
    put('.github/guidance.md', 'New trusted base guidance.\n');
    put('.agents/new.md', 'New trusted guidance.\n');
    rmSync(resolve(workspace, '.agents/retired.md'));
    git('add', '.'); git('commit', '--quiet', '-m', 'Trusted setup advance');
    const trustedSha = git('rev-parse', 'HEAD');
    git('checkout', '--quiet', head);
    const raw = execFileSync('git', ['diff', '--name-status', '-z', base, head], { cwd: workspace, encoding: 'utf8' });
    const identity = buildScope(base, head, 17, 'same-repo', raw, trustedSha, 'repair');
    const current = buildScope(base, head, 17, 'same-repo', raw, trustedSha, 'repair',
      readImmutableHunks(identity, workspace));
    const index = git('write-tree');
    restoreTrustedInputs({ workspace, trustedSha });
    assert.equal(git('rev-parse', 'HEAD'), head);
    assert.equal(git('write-tree'), index);
    assert.equal(inspectSecurityRepair(current, workspace).patch, '');
    writeFileSync(fixture.scopePath, JSON.stringify(current));
    return run({ ...fixture, current, git, put, path, trustedSha });
  });
}

for (const mutation of ['none', 'restored-again', 'tracked-guidance', 'untracked-guidance', 'ignored-guidance', 'extra', 'untracked', 'staged', 'staged-guidance', 'renamed']) {
  test(`real restored mixed C++ guidance baseline: ${mutation}`, () => {
    withRestoredGuidance(false, fixture => {
      const { current, workspace, put, git } = fixture;
      if (mutation === 'ignored-guidance') put('.git/info/exclude', '.agents/new.md\n');
      const options = driverOptions(fixture);
      delete options.inspect;
      delete options.readDiff;
      delete options.readSource;
      let launches = 0;
      let emitted;
      options.emitPrimary = value => { emitted = value; };
      options.runChild = () => {
        assert.equal(++launches, 1, 'no reviewer for guidance');
        if (mutation === 'restored-again') restoreTrustedInputs({ workspace, trustedSha: fixture.trustedSha });
        if (mutation === 'tracked-guidance') put('.github/guidance.md', 'Tampered.\n');
        if (mutation === 'untracked-guidance') put('AGENTS.md', 'Tampered addition.\n');
        if (mutation === 'ignored-guidance') put('.agents/new.md', 'Tampered ignored guidance.\n');
        if (mutation === 'extra') put(fixture.path, 'Unreported edit.\nContext.\n');
        if (mutation === 'untracked') put('unexpected.txt', 'Unexpected.\n');
        if (mutation === 'staged') { put(fixture.path, 'Staged.\n'); git('add', fixture.path); }
        if (mutation === 'staged-guidance') git('add', '.github/guidance.md');
        if (mutation === 'renamed') git('mv', fixture.path, `${fixture.path}.renamed`);
        const report = { ...createReportTemplate(current), summary: 'Immutable C++ guidance.', summaryMarkdown: SUMMARY_MD };
        const accepted = submitSecurityReport(JSON.stringify(report), current, fixture.reportPath);
        const native = inspectSecurityRepair(current, workspace);
        return { status: 0, stdout: output([
          ...call('mcpscripts-read_security_diff', {
            baseSha: current.baseSha, headSha: current.headSha, diff: readSecurityDiff(current, [], workspace),
          }, { paths_json: '[]' }),
          ...call('mcpscripts-inspect_security_repair', native),
          ...call('mcpscripts-submit_security_report', accepted),
          ...call('safeoutputs-noop', { accepted: true }), terminal(),
        ]) };
      };
      if (mutation === 'none' || mutation === 'restored-again') {
        assert.equal(runSecurityReviewDriver(options).reviewed, false);
        assert.equal(JSON.parse(readFileSync(fixture.reportPath)).summaryMarkdown, SUMMARY_MD);
        assert(emitted && !emitted.includes('New trusted base guidance'));
      } else {
        assert.throws(() => runSecurityReviewDriver(options));
        assert.equal(emitted, undefined);
      }
    });
  });
}

test('real WTA-only HEAD repair is source-approved despite newer restored trusted guidance', () => {
  withRestoredGuidance(true, fixture => {
    const { current, workspace, git } = fixture;
    const options = driverOptions(fixture);
    delete options.inspect; delete options.readDiff; delete options.readSource;
    let launches = 0;
    const originalIndex = git('write-tree');
    options.runChild = () => {
      launches++;
      const diff = readSecurityDiff(current, [], workspace);
      if (launches === 1) {
        const native = writeSecurityRepair(current, workspace, PATH, 'Bound owner.\nContext.\n');
        assert(!native.patch.includes('.github'));
        const report = { ...candidate(), baseSha: current.baseSha, headSha: current.headSha,
          scopeSha256: current.scopeSha256, checks: createReportTemplate(current).checks };
        const accepted = submitSecurityReport(JSON.stringify(report), current, fixture.reportPath);
        return { status: 0, stdout: output([
          ...call('mcpscripts-read_security_diff', { baseSha: current.baseSha, headSha: current.headSha, diff }, { paths_json: '[]' }),
          ...call('mcpscripts-submit_security_report', accepted),
          ...call('safeoutputs-noop', { accepted: true }), terminal(),
        ]) };
      }
      assert.equal(launches, 2);
      restoreTrustedInputs({ workspace, trustedSha: fixture.trustedSha });
      const native = inspectSecurityRepair(current, workspace);
      const events = [
        ...call('mcpscripts-read_security_diff', { baseSha: current.baseSha, headSha: current.headSha, diff }, { paths_json: '[]' }),
        ...['base', 'head'].flatMap(revision => call('mcpscripts-read_security_source', {
          revision, path: PATH, source: readSecuritySource(current, revision, PATH, 1, 2, workspace),
        }, { revision, path: PATH, start_line: 1, end_line: 2 }, true, revision)),
        ...call('mcpscripts-inspect_security_repair', native),
        { type: 'assistant.message', data: { phase: 'final_answer', content: JSON.stringify({
          status: 'SOURCE_PASS', headSha: current.headSha, patchSha256: native.patchSha256,
          evidence: 'Immutable source and exact production repair reviewed; tests have not run.',
        }), toolRequests: [] } }, { ...terminal(), sessionId: 'restored-verification' },
      ];
      return { status: 0, stdout: output(events) };
    };
    assert.equal(runSecurityReviewDriver(options).reviewed, true);
    assert.equal(git('write-tree'), originalIndex);
    assert.equal(JSON.parse(readFileSync(fixture.reportPath)).review.status, 'source-pass');
  });
});

test('an originally staged protected index remains rejected after trusted restoration', () => {
  withRestoredGuidance(false, fixture => {
    const { workspace, git } = fixture;
    git('add', '.github/guidance.md');
    const stagedTree = git('write-tree');
    restoreTrustedInputs({ workspace, trustedSha: fixture.trustedSha });
    assert.equal(git('write-tree'), stagedTree);
    const options = driverOptions(fixture);
    options.runChild = () => assert.fail('staged protected guidance must fail before primary');
    assert.throws(() => runSecurityReviewDriver(options), /staged protected guidance/);
  });
});

test('native inspection never excludes similarly named or nested nonprotected paths', () => {
  withRestoredGuidance(true, fixture => {
    for (const path of ['.github-other/file.md', '.agents-backup/file.md', 'docs/AGENTS.md', 'AGENTS.md.bak']) {
      fixture.put(path, 'Original.\n');
      fixture.git('add', path);
      fixture.git('commit', '--quiet', '-m', 'Outside-root baseline');
      const head = fixture.git('rev-parse', 'HEAD');
      fixture.put(path, 'Unexpected edit.\n');
      const current = buildScope(fixture.current.baseSha, head, 17, 'same-repo', `M\0${PATH}\0`,
        fixture.trustedSha, 'repair', fixture.current.immutableHunks);
      assert.throws(() => inspectSecurityRepair(current, fixture.workspace), /allowlist|outside/);
      fixture.git('checkout', '--', path);
    }
  });
});

test('source-bearing transcripts stay in memory across repair, guide, no-patch, and failure paths', () => {
  const sentinel = 'DUMMY_SOURCE_SECRET_SENTINEL_NOT_A_REAL_SECRET';
  for (const scenario of ['repair', 'guide', 'no-patch', 'primary-failure', 'primary-timeout', 'malformed-primary',
    'reviewer-failure', 'reviewer-timeout', 'reviewer-rejection', 'source-mismatch', 'emitter-failure']) {
    withFixture(fixture => {
      const guide = scenario === 'guide';
      const currentScope = guide ? buildScope(BASE, HEAD, 17, 'fork', `M\0${PATH}\0`, BASE, 'guide') : scope;
      writeFileSync(fixture.scopePath, JSON.stringify(currentScope));
      const noPatch = guide || scenario === 'no-patch';
      const options = driverOptions(fixture, reviewerEvents(), {
        candidate: () => noPatch ? { ...createReportTemplate(currentScope), summary: 'No safe repair.', summaryMarkdown: SUMMARY_MD } : candidate(),
      });
      const originalRun = options.runChild;
      const diff = `${DIFF}${sentinel}\n`;
      const patch = `${PATCH}${sentinel}\n`;
      const nativeInspection = { ...inspection, patch,
        patchSha256: createHash('sha256').update(patch).digest('hex') };
      options.inspect = () => noPatch ? { headSha: HEAD, patch: '',
        patchSha256: createHash('sha256').update('').digest('hex'), paths: [] } : nativeInspection;
      options.readDiff = () => diff;
      options.readSource = (scope, revision, path, start, end) =>
        sourceForRange(revision, path, start, end).replaceAll('source.', `source. ${sentinel}`);
      let launches = 0;
      let emitted = '';
      const diagnostics = [];
      options.logger = message => diagnostics.push(message);
      options.emitPrimary = value => {
        emitted += value;
        if (scenario === 'emitter-failure') throw new Error(sentinel);
      };
      options.runChild = (...args) => {
        launches++;
        if (guide && launches === 1) {
          const accepted = submitSecurityReport(JSON.stringify({
            ...createReportTemplate(currentScope), summary: 'Guidance only.', summaryMarkdown: SUMMARY_MD,
          }), currentScope, fixture.reportPath);
          return { status: 0, stdout: output([
            ...call('mcpscripts-read_security_diff', { baseSha: BASE, headSha: HEAD, diff }),
            ...call('mcpscripts-submit_security_report', accepted),
            ...call('safeoutputs-noop', { accepted: true }), terminal(),
          ]), stderr: sentinel };
        }
        const result = originalRun(...args);
        if (launches === 1) {
          const events = JSON.parse(`[${result.stdout.trim().split('\n').join(',')}]`);
          setNativeResult(events[1], { baseSha: BASE, headSha: HEAD, diff }, true);
          events.splice(0, 0, { type: 'assistant.message', data: { content: sentinel } });
          events.at(-1).sessionId = sentinel;
          events.at(-1).usage = { inputTokens: 7, extra: sentinel, outputTokens: sentinel };
          result.stdout = scenario === 'malformed-primary' ? sentinel : output(events);
          if (scenario === 'primary-failure') result.status = 1;
        } else {
          const events = reviewerEvents();
          setNativeResult(events[1], { baseSha: BASE, headSha: HEAD, diff }, true);
          for (const [index, revision] of [[3, 'base'], [5, 'head']]) {
            setNativeResult(events[index], { revision, path: PATH,
              source: options.readSource(scope, revision, PATH, 1, 2) });
          }
          setNativeResult(events[7], nativeInspection);
          const response = JSON.parse(events[8].data.content);
          response.patchSha256 = nativeInspection.patchSha256;
          if (scenario === 'reviewer-rejection') response.status = 'FAIL';
          events[8].data.content = JSON.stringify(response);
          result.stdout = output(events);
          if (scenario === 'reviewer-failure') result.status = 1;
          if (scenario === 'source-mismatch') {
            events[3].data.result.content = JSON.stringify({ revision: 'base', path: PATH,
              source: `1: Forged source. ${sentinel}` });
            result.stdout = output(events);
          }
        }
        if ((launches === 1 && scenario === 'primary-timeout') ||
            (launches === 2 && scenario === 'reviewer-timeout')) {
          result.status = null;
          result.signal = 'SIGKILL';
          result.error = new Error(sentinel);
        }
        return { ...result, stderr: sentinel };
      };
      let completed = false;
      if (scenario.includes('failure') || scenario.includes('rejection') || scenario.endsWith('-timeout') ||
          ['malformed-primary', 'source-mismatch'].includes(scenario)) {
        assert.throws(() => runSecurityReviewDriver(options));
      } else {
        assert.equal(runSecurityReviewDriver(options).reviewed, !noPatch);
        completed = true;
      }
      assert(launches <= 2);
      assert(!emitted.includes(sentinel));
      assert(!diagnostics.join('\n').includes(sentinel));
      const files = readdirSync(resolve(fixture.reportPath, '..'));
      assert(!files.some(path => path.startsWith('security-driver-') && path !== 'security-driver-completion.json'));
      const completionPath = join(fixture.reportPath, '..', 'security-driver-completion.json');
      assert.equal(existsSync(completionPath), completed);
      if (completed) {
        const completionBytes = readFileSync(completionPath, 'utf8');
        const completion = JSON.parse(completionBytes);
        assert.deepEqual(Object.keys(completion).sort(), ['headSha', 'reportSha256', 'scopeSha256', 'version']);
        assert.equal(completion.reportSha256, createHash('sha256').update(readFileSync(fixture.reportPath)).digest('hex'));
        assert(!completionBytes.includes(sentinel));
      }
      assert(!readFileSync(fixture.reportPath, 'utf8').includes(sentinel));
      if (emitted) {
        const messages = emitted.trim().split('\n').map(line => JSON.parse(line));
        const result = messages.at(-1);
        assert.equal(messages[0].type, 'assistant.message');
        assert.equal(JSON.parse(messages[0].data.content).headSha, HEAD);
        assert.equal(result.type, 'result');
        assert.equal(result.exitCode, 0);
        assert.match(result.sessionId, /^[0-9a-f]{64}$/);
        if (!guide) assert.deepEqual(result.usage, { inputTokens: 7 });
      }
      if (scenario === 'emitter-failure') {
        assert.equal(JSON.parse(readFileSync(fixture.reportPath)).review.status, 'pending');
      } else if (emitted) {
        const collected = readFileSync(resolve(fixture.reportPath, '..', '..', 'sandbox', 'agent', 'logs', 'events.jsonl'), 'utf8');
        assert.equal(collected, emitted);
        assert(!collected.includes(sentinel));
      }
    });
  }
});

test('existing raw evidence is neither rewritten nor deleted', () => {
  withFixture(fixture => {
    const evidence = resolve(fixture.reportPath, '..', 'security-driver-primary.jsonl');
    const original = 'DUMMY_SOURCE_SECRET_SENTINEL_NOT_A_REAL_SECRET';
    writeFileSync(evidence, original);
    assert.equal(runSecurityReviewDriver(driverOptions(fixture)).reviewed, true);
    assert.equal(readFileSync(evidence, 'utf8'), original);
  });
});

test('entrypoint never forwards source-bearing native error messages to harness stderr', () => {
  const sentinel = 'DUMMY_SOURCE_SECRET_SENTINEL_NOT_A_REAL_SECRET';
  assert.throws(() => execFileSync(process.execPath, [
    resolve('.github/scripts/ghaw-pr-security/security-review-driver.mjs'), resolve(sentinel),
  ], { cwd: process.cwd(), encoding: 'utf8', stdio: ['ignore', 'pipe', 'pipe'] }), error => {
    assert.equal(error.status, 1);
    assert(!error.stdout.includes(sentinel));
    assert(!error.stderr.includes(sentinel));
    assert.match(error.stderr, /security driver: failed/);
    return true;
  });
});

test('real failing native Git source reads capture stderr without leaking it from a subprocess', () => {
  const sentinel = 'DUMMY_SOURCE_SECRET_SENTINEL_NOT_A_REAL_SECRET';
  withSourceFixture('old\n', 'new\n', (current, workspace) => {
    const module = pathToFileURL(resolve('.github/skills/pr-security/scripts/security-review.mjs')).href;
    const program = `
      import { readSecuritySource } from ${JSON.stringify(module)};
      try {
        readSecuritySource(${JSON.stringify(current)}, 'head', ${JSON.stringify(`${sentinel}.rs`)},
          1, 1, ${JSON.stringify(workspace)});
        process.exitCode = 2;
      } catch (error) {
        if (!error.cause?.stderr?.includes(${JSON.stringify(sentinel)})) process.exitCode = 3;
        else process.exitCode = 1;
        process.stderr.write(error.message + '\\n');
      }
    `;
    assert.throws(() => execFileSync(process.execPath, ['--input-type=module', '--eval', program], {
      cwd: workspace, encoding: 'utf8', stdio: ['ignore', 'pipe', 'pipe'],
    }), error => {
      assert.equal(error.status, 1);
      assert(!error.stdout.includes(sentinel));
      assert(!error.stderr.includes(sentinel));
      assert.match(error.stderr, /raw diagnostics withheld/);
      return true;
    });
  });
});

test('candidate-owned scope and mismatched repair paths are rejected before approval', () => {
  withFixture(fixture => {
    const scopePath = join(fixture.workspace, 'scope.json');
    writeFileSync(scopePath, JSON.stringify(scope));
    assert.throws(() => runSecurityReviewDriver({ ...driverOptions(fixture), scopePath }), /outside/);
  });

  withFixture(fixture => {
    const options = driverOptions(fixture);
    options.inspect = () => ({ ...inspection, paths: ['tools/wta/src/unreported.rs'] });
    assert.throws(() => runSecurityReviewDriver(options), /do not match/);
    assert.equal(JSON.parse(readFileSync(fixture.reportPath)).review.status, 'pending');
  });
});

test('failed primary and forged approval stop before any reviewer process starts', () => {
  withFixture(fixture => {
    let calls = 0;
    const options = driverOptions(fixture);
    options.runChild = () => {
      calls++;
      return { status: 1, stdout: '' };
    };
    assert.throws(() => runSecurityReviewDriver(options), /primary CLI failed/);
    assert.equal(calls, 1);
  });
  withFixture(fixture => {
    const options = driverOptions(fixture, reviewerEvents(), { candidate: () => {
      const report = candidate();
      report.review = { ...report.review, status: 'source-pass', headSha: HEAD, patchSha256: DIGEST };
      return report;
    } });
    const original = readFileSync(fixture.reportPath, 'utf8');
    assert.throws(() => runSecurityReviewDriver(options), /cannot claim trusted/);
    assert.equal(readFileSync(fixture.reportPath, 'utf8'), original);
  });
});

test('twenty compact medium findings expand above 16 KiB without losing unchanged driver guidance', () => {
  withFixture(fixture => {
    const report = {
      ...createReportTemplate(scope), summary: 'Medium advice only.', summaryMarkdown: SUMMARY_MD,
      findings: Array.from({ length: 20 }, (_, index) => ({
        rule: 'medium-advice', severity: 'medium', confidence: 'medium', category: 'session-routing',
        file: PATH, startLine: index + 1, endLine: index + 1,
        observed: 'x', expected: 'x', impact: 'x',
        evidence: Array.from({ length: 3 }, (_, trace) => ({
          kind: 'source-trace', reference: String(trace + 1), detail: 'x',
        })),
        proposedFix: 'x', validation: 'x', fixDisposition: { state: 'advice-only', reason: 'x' },
      })),
    };
    const compact = JSON.stringify(report);
    assert(Buffer.byteLength(compact) < 10 * 1024);
    const expectedBytes = serializeSecurityReport(validateCandidate(report, scope));
    assert(Buffer.byteLength(expectedBytes) > 16 * 1024);
    assert(Buffer.byteLength(expectedBytes) < SECURITY_REPORT_MAX_BYTES);
    const options = driverOptions(fixture, [], { candidate: () => report });
    options.inspect = () => ({
      headSha: HEAD, patch: '', patchSha256: createHash('sha256').update('').digest('hex'), paths: [],
    });
    let emitted = false;
    options.emitPrimary = () => { emitted = true; };
    assert.equal(runSecurityReviewDriver(options).reviewed, false);
    assert.equal(emitted, true);
    assert.equal(readFileSync(fixture.reportPath, 'utf8'), expectedBytes);
    assert.equal(JSON.parse(expectedBytes).findings.length, 20);
  });
});

test('oversized serialized expansion rejects atomically before native destination truncation', () => {
  withFixture(({ reportPath }) => {
    let nested = [];
    for (let depth = 0; depth < 250; depth++) nested = [nested];
    const report = { ...createReportTemplate(scope), summary: 'No repair proposed.', extra: nested };
    const compact = JSON.stringify(report);
    assert(Buffer.byteLength(compact) < 10 * 1024);
    assert.throws(() => validateCandidate(report, scope));
    assert(Buffer.byteLength(`${JSON.stringify(report, null, 2)}\n`) > SECURITY_REPORT_MAX_BYTES);
    const original = readFileSync(reportPath, 'utf8');
    assert.throws(() => serializeSecurityReport(report), /64 KiB native output limit/);
    assert.throws(() => submitSecurityReport(compact, scope, reportPath));
    assert.equal(readFileSync(reportPath, 'utf8'), original);
    assert.throws(() => submitSecurityReport('{malformed', scope, reportPath));
    assert.equal(readFileSync(reportPath, 'utf8'), original);
  });
});

test('driver rejects physical report files beyond the shared serialized bound without modification', () => {
  withFixture(fixture => {
    const oversized = 'x'.repeat(SECURITY_REPORT_MAX_BYTES + 1);
    const options = driverOptions(fixture);
    options.runChild = () => {
      writeFileSync(fixture.reportPath, oversized);
      return { status: 0, stdout: output([
        ...call('mcpscripts-read_security_diff', { baseSha: BASE, headSha: HEAD, diff: DIFF }),
        ...call('mcpscripts-submit_security_report', { accepted: true }),
        ...call('safeoutputs-noop', { accepted: true }), terminal(),
      ]) };
    };
    assert.throws(() => runSecurityReviewDriver(options), /native size bound/);
    assert.equal(readFileSync(fixture.reportPath, 'utf8'), oversized);
  });
});
