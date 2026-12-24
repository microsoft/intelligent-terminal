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
const body = `<!-- ${workflow} -->\n<!-- reviewed-head: ${head} -->\n<!-- comparison-base: ${base} -->\n` +
  '<!-- review-state: complete -->\n\nAction needed\n\n| HIGH | Fix removal |\n| MEDIUM | Fix addition |\n| LOW | Advisory |';
const bot = { login: 'github-actions[bot]' };
process.env.GITHUB_RUN_ID = '123';
process.env.GITHUB_RUN_ATTEMPT = '1';

function fixture(options = {}) {
  const calls = [], updates = [], warnings = [], reviews = [];
  let gets = 0;
  const pulls = {
    listReviews: Symbol('reviews'),
    listReviewComments: Symbol('comments'),
    listCommentsForReview: Symbol('associated'),
    listFiles: Symbol('files'),
    async get() {
      return { data: { state: 'open', head: { sha: ++gets === options.staleAt ? base : head },
        base: { sha: base }, ...options.pr } };
    },
    async createReview(request) {
      calls.push(request);
      if (options.reject) throw new Error('line rejected');
      const data = { id: 700, commit_id: head, state: 'COMMENTED', user: bot, body: request.body };
      reviews.push(data);
      if (options.lostResponse) throw new Error('response lost');
      return { data };
    },
    async updateReview(request) { updates.push(request); },
  };
  const github = {
    rest: { pulls },
    async paginate(method, args) {
      assert.equal(args.per_page, 100);
      if (method === pulls.listReviews) return reviews;
      if (method === pulls.listCommentsForReview) {
        assert.equal(args.review_id, 700);
        if (options.failAssociation) throw new Error('unavailable');
        return (calls[0]?.comments ?? []).map((comment, i) => ({ ...comment, user: bot,
          id: i + 900, pull_request_review_id: options.foreignAssociation ? 701 : 700 }));
      }
      if (options.failRead) throw new Error('unavailable');
      return method === pulls.listReviewComments ? options.existing ?? [] : [
        { filename: 'src/file.cpp', patch }, { filename: 'truncated.cpp' }
      ];
    }
  };
  const core = { warning: warning => warnings.push(warning) };
  return { calls, updates, warnings,
    publish: (findings, actionable, report = body) =>
      publishReviewThreads({ github, core, target, workflow, head, base, body: report, findings, actionable }) };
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

test('one COMMENT groups verified HIGH/MEDIUM lines with a severity overview and retains the checkpoint', async () => {
  const { calls, updates, publish } = fixture();
  const checkpoint = await publish([
    finding('adding'), finding('removing', { severity: 'HIGH', line: 11, side: 'LEFT' }),
    finding('context', { line: 13 }), finding('nit', { severity: 'LOW' }),
    finding('truncated', { path: 'truncated.cpp' }), finding('bad-id\n<!--', {})
  ]);
  assert.equal(calls.length, 1);
  const [review] = calls;
  assert.equal(review.event, 'COMMENT');
  assert.equal(review.commit_id, head);
  assert.deepEqual(review.comments.map(c => [c.side, c.line]), [['LEFT', 11], ['RIGHT', 12]]);
  assert.ok(review.comments[0].body.startsWith(`${marker('removing')}\n**HIGH**`));
  assert.ok(review.comments[1].body.includes('@\u200bowner'));
  assert.match(review.comments[0].body, /Fixed.*Won’t fix.*Deferred.*leave it open/);
  assert.match(review.body, /\| LOW \| Advisory/);
  assert.match(checkpoint, /#pullrequestreview-700/);
  assert.equal(checkpoint.split('\n', 4).join('\n'), body.split('\n', 4).join('\n'));
  assert.equal(updates[0].review_id, 700);
  assert.match(updates[0].body, /removing.*#discussion_r900/);
  assert.match(updates[0].body, /adding.*#discussion_r901/);
  assert.match(updates[0].body, /truncated.*Summary only/);
});

test('ignores previous open, resolved or outdated bot roots; never trusts users or replies', async () => {
  const existing = [
    { id: 42, body: marker('already-open'), user: bot },
    { id: 44, body: marker('already-resolved'), user: bot, line: null },
    { body: marker('spoofed'), user: { login: 'someone' } },
    { body: marker('reply'), user: { login: 'github-actions[bot]' }, in_reply_to_id: 43 }
  ];
  const { calls, publish } = fixture({ existing });
  await publish(['already-open', 'already-resolved', 'spoofed', 'spoofed', 'reply'].map(id => finding(id)));
  assert.deepEqual(calls[0].comments.map(c => c.body.split('\n')[0]), [marker('spoofed'), marker('reply')]);
  assert.match(calls[0].body, /already-resolved.*Existing thread.*#discussion_r44/);
  assert.doesNotMatch(calls[0].body, /already-resolved.*(?:Fixed|Resolved)/);
});

test('canonical findings do not reopen resolved threads when a model chooses a new ID', async () => {
  const original = fixture();
  await original.publish([finding('old-key', { canonicalId: 'validated-finding' })]);
  const rerun = fixture({ existing: [{ id: 77, body: original.calls[0].comments[0].body, user: bot, line: null }] });
  await rerun.publish([finding('new-key', { canonicalId: 'validated-finding' })]);
  assert.equal(rerun.calls[0].comments.length, 0);
  assert.match(rerun.calls[0].body, /new-key.*#discussion_r77/);
});

test('an unanchorable duplicate cannot suppress a valid ID or canonical nomination', async () => {
  const { calls, publish } = fixture();
  await publish([
    finding('same-id', { path: 'truncated.cpp' }),
    finding('same-id'),
    finding('first-canonical', { line: 13, canonicalId: 'canonical-finding' }),
    finding('valid-canonical', { line: 11, canonicalId: 'canonical-finding' }),
  ]);
  assert.deepEqual(calls[0].comments.map(c => c.body.split('\n')[0]),
    [marker('same-id'), marker('valid-canonical')]);
});

test('bounds the batch and uses the full checkpoint if the API rejects publication', async () => {
  const candidates = Array.from({ length: 8 }, (_, id) => finding(`issue-${id}`));
  const failed = fixture({ reject: true });
  assert.equal(await failed.publish(candidates), body);
  assert.equal(failed.calls.length, 1);
  assert.equal(failed.calls[0].comments.length, 5);
  assert.equal(failed.warnings.length, 1);
});

test('an accepted POST with lost response is recovered, not submitted again', async () => {
  const { calls, publish } = fixture({ lostResponse: true });
  const findings = [finding('accepted')];
  assert.match(await publish(findings), /#pullrequestreview-700/);
  assert.match(await publish(findings), /#pullrequestreview-700/);
  const changed = `${body}\nNew actionable finding`;
  assert.equal(await publish([finding('new-finding')], false, changed), changed);
  assert.equal(calls.length, 1);
});

test('unverified associations never acquire links; missing diff evidence delivers a body-only review', async () => {
  for (const options of [{ failAssociation: true }, { foreignAssociation: true }]) {
    const { calls, updates, publish } = fixture(options);
    await publish([finding('unverified')]);
    assert.match(calls[0].body, /unverified.*Summary only/);
    assert.equal(updates.length, 0);
  }
  const { calls, publish } = fixture({ failRead: true });
  await publish([finding('missing')]);
  assert.deepEqual(calls[0].comments, []);
  assert.match(calls[0].body, /missing.*Summary only/);
});

test('clean, LOW-only and stale runs do not submit; post-write drift does not advance the checkpoint', async () => {
  const clean = fixture();
  assert.equal(await clean.publish([]), body);
  assert.equal(await clean.publish([finding('low', { severity: 'LOW' })]), body);
  assert.equal(clean.calls.length, 0);
  for (const options of [{ pr: { head: { sha: base } } },
    { pr: { base: { sha: head } } }, { pr: { draft: true } }, { pr: { state: 'closed' } }]) {
    const { calls, publish } = fixture(options);
    assert.equal(await publish([finding('stale')]), null);
    assert.equal(calls.length, 0);
  }
  const raced = fixture({ staleAt: 2 });
  assert.equal(await raced.publish([finding('race')]), null);
  assert.equal(raced.calls.length, 1);
});

test('structured actionable findings without anchors can submit a summary-only review', async () => {
  const { calls, publish } = fixture();
  await publish([{ id: 'cross-cutting', severity: 'HIGH', message: 'Keep one owner.' }]);
  assert.deepEqual(calls[0].comments, []);
  assert.match(calls[0].body, /cross-cutting.*Summary only/);
});

test('oversized native overview falls back only while the admitted snapshot is current', async () => {
  const report = body.padEnd(65530, 'x');
  const current = fixture();
  assert.equal(await current.publish([finding('large')], false, report), report);
  assert.equal(current.calls.length, 0);
  const stale = fixture({ staleAt: 1 });
  assert.equal(await stale.publish([finding('large')], false, report), null);
  assert.equal(stale.calls.length, 0);
});
