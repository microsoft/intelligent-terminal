import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import test from 'node:test';
import { decideReview, selectReviewComment } from './incremental-review.mjs';

const workflow = 'test-review';
const checkpoint = (base, head, state = 'complete') => ({
    id: 12, user: { login: 'github-actions[bot]' },
    body: `<!-- ${workflow} -->\n<!-- reviewed-head: ${head} -->\n<!-- comparison-base: ${base} -->\n<!-- review-state: ${state} -->\n\nprior findings`,
});

test('only the latest bot-owned workflow comment can establish a checkpoint', () => {
    const bot = checkpoint('a'.repeat(40), 'b'.repeat(40));
    const forged = { ...bot, id: 13, user: { login: 'contributor' } };
    const other = { ...bot, id: 14, body: bot.body.replace(workflow, 'other-review') };
    assert.equal(selectReviewComment([other, bot, forged], workflow, 'owner/repo'), bot);
    const architecture = { ...bot,
        body: '## Architecture and design review\n<!-- gh-aw-workflow-call-id: owner/repo/ghaw-pr-architecture-design -->' };
    assert.equal(selectReviewComment([architecture], 'ghaw-pr-architecture-design', 'owner/repo'), architecture);
});

test('incremental decisions use immutable Git ancestry and both rename endpoints', t => {
    const cwd = mkdtempSync(join(tmpdir(), 'incremental-review-'));
    t.after(() => rmSync(cwd, { force: true, recursive: true }));
    const git = (...args) => execFileSync('git', ['-c', 'commit.gpgsign=false', ...args], { cwd, encoding: 'utf8' }).trim();
    git('init', '-q');
    git('config', 'user.name', 'Test');
    git('config', 'user.email', 'test@example.invalid');
    git('config', 'core.autocrlf', 'false');
    const commit = (file, content) => {
        writeFileSync(join(cwd, file), content);
        git('add', '--', file);
        git('commit', '-qm', file);
        return git('rev-parse', 'HEAD');
    };
    const base = commit('readme.md', 'base\n');
    const reviewed = commit('source.cpp', 'reviewed\n');
    const docs = commit('readme.md', 'docs only\n');
    const source = commit('source.cpp', 'in scope\n');
    git('mv', 'source.cpp', 'source.txt');
    git('commit', '-qm', 'rename out of scope');
    const renamed = git('rev-parse', 'HEAD');
    git('checkout', '-q', '--detach', base);
    const rewritten = commit('source.cpp', 'force push\n');
    const plan = overrides => decideReview({ workflow, cwd, base, head: docs,
        inScope: path => path.endsWith('.cpp'), comment: checkpoint(base, reviewed), ...overrides });
    const full = { mode: 'full', review_base_sha: base, prior_comment_id: '' };
    assert.deepEqual(plan(), { mode: 'skip', review_base_sha: reviewed, prior_comment_id: '12' });
    assert.deepEqual(plan({ head: reviewed }), plan());
    assert.deepEqual(plan({ head: source }), { mode: 'delta', review_base_sha: reviewed, prior_comment_id: '12' });
    assert.equal(plan({ head: renamed, comment: checkpoint(base, source) }).mode, 'delta');
    assert.deepEqual(plan({ head: rewritten }), full);
    assert.deepEqual(plan({ comment: checkpoint(reviewed, reviewed) }), full);
    assert.deepEqual(plan({ comment: checkpoint(base, 'f'.repeat(40)) }), full);
    assert.deepEqual(plan({ comment: checkpoint(base, reviewed, 'failed') }), full);
    assert.deepEqual(plan({ comment: { ...checkpoint(base, reviewed), body: `<!-- ${workflow} -->` } }), full);
    assert.deepEqual(plan({ comment: undefined }), full);
});
