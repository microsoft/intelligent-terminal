import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { execFileSync } from 'node:child_process';
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { dirname, resolve } from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';
import test from 'node:test';
import { securityDiffPage, readSecurityDiff, readSecurityDiffPage } from '../../../skills/pr-security/scripts/security-review.mjs';
import { parseTranscript, validateCompleteDiffCoverage } from '../security-review-driver.mjs';
import { restoreHostedSecurityProfile } from '../restore-security-review-trusted-inputs.mjs';
import { captureDiffProducer } from './security-review-diff-producer.fixture.mjs';

const scope = { baseSha: '1'.repeat(40), headSha: '2'.repeat(40),
  changedFiles: [{ status: 'M', path: 'file.txt' }] };
const toolName = 'mcpscripts-read_security_diff';
function call(page, offset = page.offset) {
  const text = JSON.stringify(page);
  return { toolName, arguments: { paths_json: '[]', offset },
    result: { content: text, contents: [{ type: 'text', text }] } };
}
function pages(diff) {
  const result = [];
  let offset = 0;
  do {
    const page = securityDiffPage(scope, diff, offset);
    result.push(call(page));
    offset = page.nextOffset;
  } while (offset !== null);
  return result;
}

test('versioned pages bound serialized bytes, preserve Unicode, and reassemble the full diff', () => {
  for (const diff of ['', 'x'.repeat(48000), '\0\\\n😀'.repeat(5000)]) {
    const calls = pages(diff);
    assert.equal(calls.map(call => JSON.parse(call.result.contents[0].text).diff).join(''), diff);
    for (const { result } of calls) {
      assert(Buffer.byteLength(result.contents[0].text) <= 8192);
      assert(!/^[\uDC00-\uDFFF]|[\uD800-\uDBFF]$/.test(JSON.parse(result.contents[0].text).diff));
    }
    validateCompleteDiffCoverage(calls, scope, () => diff);
  }
  for (const offset of [-1, 0.5, NaN, 2 ** 54, 4]) {
    assert.throws(() => securityDiffPage(scope, 'abc', offset), /page offset/);
  }
  assert.throws(() => securityDiffPage(scope, '😀', 1), /page offset/);
});

test('missing pages, repeated first pages and cross-selection fragments never establish coverage', () => {
  const diff = 'x'.repeat(12000);
  const calls = pages(diff);
  for (const incomplete of [[calls[0]], [calls[0], calls[0]], [calls[0], calls.at(-1)],
    [calls[0], { ...calls[1], arguments: { paths_json: '["file.txt"]', offset: 4096 } }, calls.at(-1)]]) {
    assert.throws(() => validateCompleteDiffCoverage(incomplete, scope, () => diff), /complete immutable/);
  }
});

test('native block, model-delivery, page version, identity and byte mismatches fail closed', () => {
  const original = securityDiffPage(scope, 'immutable');
  const changed = page => call({ ...original, ...page });
  const ambiguous = call(original);
  ambiguous.result.contents.push({ type: 'text', text: JSON.stringify(original) });
  const missing = call(original);
  delete missing.result.contents;
  const projection = call(original);
  projection.result.content = 'Tool output saved elsewhere';
  const wrongNative = call(original);
  wrongNative.result.contents[0].text = '{}';
  for (const invalid of [missing, ambiguous, projection, wrongNative,
    changed({ version: 2 }), changed({ headSha: '3'.repeat(40) }),
    changed({ baseSha: '3'.repeat(40) }), changed({ diff: 'altered' }),
    changed({ nextOffset: 3 }), changed({ totalLength: 900 }), call(original, 1)]) {
    assert.throws(() => validateCompleteDiffCoverage([invalid], scope, () => 'immutable'), /complete immutable/);
  }
});

const runtime = process.env.SECURITY_COPILOT_RUNTIME;
const wrapper = process.env.SECURITY_GHAW_PROCESS_MODULE;
const skip = !runtime || !wrapper ? 'requires pinned producer artifacts; see diff-evidence-contract.md' : false;
function producerRoot() {
  const hash = path => createHash('sha256').update(readFileSync(path)).digest('hex');
  assert.equal(JSON.parse(readFileSync(resolve(runtime, 'package.json'), 'utf8')).version, '1.0.90');
  assert.equal(hash(resolve(runtime, 'schemas/session-events.schema.json')),
    'c1b43f27c015b87bbb74072c6591227e860d6b1862aed9edecfe5aacd29a16c3');
  assert.equal(hash(wrapper), '4024a75c37693740f8456e32ce5b5ba0f556a79c35bc49165646554be2540b51');
  // Artifacts stay under the repository's designated directory, never a user's
  // checkout/config or a shared installed runtime.
  const artifacts = resolve(dirname(fileURLToPath(import.meta.url)), '../../../..', 'Generated Files');
  mkdirSync(artifacts, { recursive: true });
  return mkdtempSync(resolve(artifacts, 'security-diff-contract-'));
}

test('released CLI loads Security in fresh sessions with phase-specific native tools', {
  skip, timeout: 200_000,
}, async t => {
  const root = producerRoot();
  t.after(() => rmSync(root, { recursive: true, force: true, maxRetries: 10, retryDelay: 100 }));
  const workspace = resolve(root, 'git');
  const profile = readFileSync(new URL('../../../agents/security.agent.md', import.meta.url));
  const instructions = profile.toString('utf8').replaceAll('\r\n', '\n').split('\n---\n')[1].trim();
  mkdirSync(resolve(workspace, '.github', 'agents'), { recursive: true });
  const path = '.github/agents/security.agent.md';
  writeFileSync(resolve(workspace, path), profile);
  const git = (...args) => execFileSync('git', ['-c', 'core.hooksPath=', '-c', 'core.autocrlf=false', ...args], { cwd: workspace });
  git('init', '--quiet');
  git('add', path);
  git('-c', 'user.name=Fixture', '-c', 'user.email=fixture@example.invalid', 'commit', '--quiet', '-m', 'Portable profile');
  restoreHostedSecurityProfile({ workspace, trustedSha: git('rev-parse', 'HEAD').toString().trim() });
  const sessions = new Set();
  for (const phase of ['guide', 'repair', 'reviewer']) {
    const { stdout, turns, mockCalls } = await captureDiffProducer({ runtime, wrapper, root, workspace, phase });
    const reads = ['read_security_diff', 'read_security_source'];
    if (phase !== 'guide') reads.push('inspect_security_repair');
    const expected = [...reads];
    if (phase === 'repair') expected.push('write_security_repair');
    const visible = ['view', ...expected.map(name => `mcpscripts-${name}`)];
    if (phase !== 'reviewer') visible.push('skill', 'mcpscripts-submit_security_report',
      'mcpscripts-read_ci_security_findings', 'mcpscripts-propose_ci_warning_decisions', 'safeoutputs-noop');
    const outputs = phase === 'reviewer' ? [] : ['submit_security_report', 'noop'];
    assert.deepEqual(mockCalls, [...expected, ...outputs], phase);
    visible.sort();
    for (const turn of turns) assert.deepEqual(turn.tools, visible, phase);
    const { messages } = turns[0];
    assert(messages.some(m => m.role === 'system' && m.content.replaceAll('\r\n', '\n').includes(instructions)),
      `Security instructions must reach the model in ${phase}`);
    assert.deepEqual(messages.map(m => m.role), ['system', 'user']);
    assert.equal(messages[1].content.includes('Primary contract input.'), phase !== 'reviewer');
    assert.equal(messages[1].content.includes('Trusted verification input.'), phase === 'reviewer');
    const results = turns.slice(1).map(turn => turn.result);
    if (phase !== 'repair') {
      assert.match(results.splice(reads.length, 1)[0], /'mcpscripts-write_security_repair' does not exist/);
      assert.throws(() => parseTranscript(stdout, visible), /unknown, recursive, or replayed tool invocation/);
    } else parseTranscript(stdout, visible);
    assert.deepEqual(results.map(text => JSON.parse(text).mock), mockCalls);
    // The CLI emits a failed execution even for a tool absent from its catalog.
    const events = stdout.trim().split(/\r?\n/).map(line => JSON.parse(line));
    assert.deepEqual(events.filter(e => e.type === 'tool.execution_complete').map(e => e.data.success),
      [...reads.map(() => true), phase === 'repair', ...outputs.map(() => true)]);
    assert.equal(events.at(-1).type, 'result');
    assert(events.at(-1).sessionId);
    sessions.add(events.at(-1).sessionId);
    t.diagnostic(`${phase}: ${visible.join(', ')}; mock write ${phase === 'repair' ? 'accepted' : 'denied'}`);
  }
  assert.equal(sessions.size, 3);
});

test('released CLI and pinned gh-aw wrapper deliver real Git pages without model-facing truncation', {
  skip, timeout: 150_000,
}, async t => {
  const root = producerRoot();
  const workspace = resolve(root, 'git');
  mkdirSync(workspace);
  const git = (args, input) => execFileSync('git', ['-c', 'core.hooksPath=/dev/null',
    '--no-pager', ...args], { cwd: workspace, input, encoding: 'utf8', timeout: 30_000 });
  try {
    git(['init', '--quiet']);
    const tree = text => {
      const blob = git(['hash-object', '-w', '--stdin'], text).trim();
      git(['update-index', '--add', '--cacheinfo', `100644,${blob},file.txt`]);
      return git(['write-tree']).trim();
    };
    const current = { ...scope, baseSha: tree('original\n'), headSha: tree(`${'changed-'.repeat(6000)}\n`) };
    const scopePath = resolve(root, 'scope.json');
    writeFileSync(scopePath, JSON.stringify(current));
    const diff = readSecurityDiff(current, [], workspace);
    assert(diff.length > 40000);
    const unpaged = await captureDiffProducer({ runtime, wrapper, root, workspace, scopePath, mode: 'unpaged' });
    const oldCalls = parseTranscript(unpaged.stdout, [toolName]).calls;
    assert.equal(oldCalls.length, 1);
    assert.equal(JSON.parse(oldCalls[0].result.contents[0].text).diff, diff);
    assert.notEqual(oldCalls[0].result.content, oldCalls[0].result.contents[0].text,
      'negative control must reproduce real model-facing truncation');
    assert.throws(() => validateCompleteDiffCoverage(oldCalls, current, () => diff), /complete immutable/);

    const paged = await captureDiffProducer({ runtime, wrapper, root, workspace, scopePath, mode: 'paged' });
    const calls = parseTranscript(paged.stdout, [toolName]).calls;
    assert(calls.length > 1);
    assert.equal(paged.receivedPages.length, calls.length);
    for (let index = 0; index < calls.length; index++) {
      const expected = readSecurityDiffPage(current, [], calls[index].arguments.offset, workspace);
      assert.deepEqual(JSON.parse(calls[index].result.contents[0].text), expected);
      assert.equal(calls[index].result.content, calls[index].result.contents[0].text);
      assert.deepEqual(paged.receivedPages[index], expected, 'provider actually received the same full page');
    }
    assert.equal(paged.receivedPages.map(page => page.diff).join(''), diff);
    validateCompleteDiffCoverage(calls, current, () => diff);
    assert.throws(() => validateCompleteDiffCoverage(calls.slice(1), current, () => diff), /complete immutable/);
    if (process.env.SECURITY_BASELINE_DRIVER) {
      const baseline = await import(pathToFileURL(process.env.SECURITY_BASELINE_DRIVER).href);
      assert.throws(() => baseline.validateCompleteDiffCoverage(calls, current, () => diff), /complete immutable/);
    }
    t.diagnostic(JSON.stringify({
      immutableDiffBytes: Buffer.byteLength(diff),
      immutableDiffSha256: createHash('sha256').update(diff).digest('hex'),
      unpagedModelBytes: Buffer.byteLength(oldCalls[0].result.content),
      unpagedNativeBytes: Buffer.byteLength(oldCalls[0].result.contents[0].text),
      deliveredPages: calls.length,
      baselineRejected: Boolean(process.env.SECURITY_BASELINE_DRIVER),
    }));
  } finally {
    rmSync(root, { recursive: true, force: true, maxRetries: 10, retryDelay: 100 });
  }
});
