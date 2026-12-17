// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import assert from 'node:assert/strict';
import test from 'node:test';
import { publishReviewThreads, splitReviewReport } from './review-threads.mjs';

const head = 'a'.repeat(40);
const base = 'b'.repeat(40);
const workflow = 'ghaw-pr-architecture-design';
const target = { owner: 'owner', repo: 'repo', pull_number: 17 };
const finding = (id, fields = {}) => ({
  id, severity: 'MEDIUM', path: 'src/file.cpp', line: 12, side: 'RIGHT',
  message: 'Pass the new value instead of the old one, @owner.', ...fields
});
const marker = id => `<!-- gh-aw-review-thread:${workflow}:${id} -->`;
const patch = '@@ -10,3 +10,4 @@\n context\n-old\n+new1\n+new2\n context';

function fixture(options = {}) {
  const calls = [], warnings = [];
  const pulls = {
    listReviewComments: Symbol('comments'),
    listFiles: Symbol('files'),
    async get() {
      return { data: { state: 'open', head: { sha: head }, base: { sha: base }, ...options.pr } };
    },
    async createReviewComment(comment) {
      calls.push(comment);
      if (options.failFirst && calls.length === 1) throw new Error('line rejected');
    }
  };
  const github = {
    rest: { pulls },
    async paginate(method, args) {
      assert.equal(args.per_page, 100);
      if (options.failRead) throw new Error('unavailable');
      return method === pulls.listReviewComments ? options.existing ?? [] : [
        { filename: 'src/file.cpp', patch }, { filename: 'truncated.cpp' }
      ];
    }
  };
  const core = { warning: warning => warnings.push(warning) };
  return { calls, warnings,
    publish: findings => publishReviewThreads({ github, core, target, workflow, head, base, findings }) };
}

test('only the structured appendix is removed; invalid metadata leaves the full finding table', () => {
  const summary = '⚠️ Action needed: 1 MEDIUM\n\n| MEDIUM | Issue and fix |';
  assert.deepEqual(splitReviewReport(summary), { summary, findings: [] });
  const findings = [finding('stale-value')];
  const rawFindings = [{ ...findings[0], canonicalId: 'untrusted' }];
  assert.deepEqual(splitReviewReport(`${summary}\n\`\`\`gh-aw-review-threads\n${JSON.stringify(rawFindings)}\n\`\`\``),
    { summary, findings });
  assert.deepEqual(splitReviewReport(`${summary}\r\n\`\`\`gh-aw-review-threads\r\n[invalid\r\n\`\`\``),
    { summary, findings: [] });
  const incomplete = `${summary}\n\`\`\`gh-aw-review-threads\n${JSON.stringify(findings)}`;
  assert.deepEqual(splitReviewReport(incomplete), { summary: incomplete, findings: [] });
});

test('posts only HIGH/MEDIUM changed lines, pinned to the reviewed commit', async () => {
  const { calls, publish } = fixture();
  await publish([
    finding('adding'), finding('removing', { severity: 'HIGH', line: 11, side: 'LEFT' }),
    finding('context', { line: 13 }), finding('nit', { severity: 'LOW' }),
    finding('truncated', { path: 'truncated.cpp' }), finding('bad-id\n<!--', {})
  ]);
  assert.deepEqual(calls.map(c => [c.commit_id, c.side, c.line]), [[head, 'LEFT', 11], [head, 'RIGHT', 12]]);
  assert.ok(calls[0].body.startsWith(`${marker('removing')}\n**HIGH**`));
  assert.ok(calls[1].body.includes('@\u200bowner'));
});

test('ignores previous open, resolved or outdated bot roots; never trusts users or replies', async () => {
  const existing = [
    { body: marker('already-open'), user: { login: 'github-actions[bot]' } },
    { body: marker('already-resolved'), user: { login: 'github-actions[bot]' }, line: null },
    { body: marker('spoofed'), user: { login: 'someone' } },
    { body: marker('reply'), user: { login: 'github-actions[bot]' }, in_reply_to_id: 43 }
  ];
  const { calls, publish } = fixture({ existing });
  await publish(['already-open', 'already-resolved', 'spoofed', 'spoofed', 'reply'].map(id => finding(id)));
  assert.deepEqual(calls.map(c => c.body.split('\n')[0]), [marker('spoofed'), marker('reply')]);
});

test('canonical findings do not reopen resolved threads when a model chooses a new ID', async () => {
  const original = fixture();
  await original.publish([finding('old-key', { canonicalId: 'validated-finding' })]);
  const rerun = fixture({ existing: [{ body: original.calls[0].body,
    user: { login: 'github-actions[bot]' }, line: null }] });
  await rerun.publish([finding('new-key', { canonicalId: 'validated-finding' })]);
  assert.equal(rerun.calls.length, 0);
});

test('bounds writes and isolates an unpostable finding; stale or unreadable evidence fails closed', async () => {
  const candidates = Array.from({ length: 8 }, (_, id) => finding(`issue-${id}`));
  const failed = fixture({ failFirst: true });
  await failed.publish(candidates);
  assert.equal(failed.calls.length, 5);
  assert.equal(failed.warnings.length, 1);

  for (const options of [{ failRead: true }, { pr: { head: { sha: base } } },
    { pr: { base: { sha: head } } }, { pr: { draft: true } }, { pr: { state: 'closed' } }]) {
    const { calls, publish } = fixture(options);
    await publish(candidates);
    assert.equal(calls.length, 0);
  }
});
