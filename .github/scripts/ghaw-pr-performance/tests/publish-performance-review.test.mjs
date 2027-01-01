import assert from 'node:assert/strict';
import { mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import test from 'node:test';
import { publishPerformanceReview } from '../publish-performance-review.mjs';

function makeFixture(t) {
    const dir = mkdtempSync(join(tmpdir(), 'perf-pub-'));
    t.after(() => rmSync(dir, { recursive: true, force: true }));
    const head = 'a'.repeat(40);
    const base = 'b'.repeat(40);
    const repoObj = { id: 1, full_name: 'microsoft/intelligent-terminal' };
    const pr = {
        number: 42, state: 'open', draft: false,
        head: { sha: head, ref: 'feature', repo: repoObj },
        base: { sha: base, ref: 'main', repo: repoObj },
    };
    const admissionFile = join(dir, 'admission.json');
    writeFileSync(admissionFile, JSON.stringify({
        pull: pr, comparisonBase: base, reviewMode: 'full', reviewBaseSha: base,
        ciRunId: '100', ciRunAttempt: '1',
    }));
    const outputFile = join(dir, 'agent_output.json');
    const comments = [], checks = [];
    const github = {
        paginate: async () => [],
        rest: {
            issues: {
                listComments: 'listComments',
                createComment: async arg => { comments.push(arg); },
                updateComment: async arg => { comments.push(arg); },
            },
            pulls: { get: async () => ({ data: pr }) },
            checks: { create: async arg => { checks.push(arg); } },
        },
    };
    const context = {
        repo: { owner: 'microsoft', repo: 'intelligent-terminal' },
        runId: 200,
        serverUrl: 'https://github.com',
        payload: { repository: repoObj },
    };
    const core = {
        warning() {},
        summary: { addRaw() { return this; }, async write() {} },
    };
    const env = {
        AGENT_RESULT: 'success',
        DETECTION_SUCCESS: 'true',
        GH_AW_AGENT_OUTPUT: outputFile,
        ADMISSION_FILE: admissionFile,
        GITHUB_RUN_ID: '200',
        GITHUB_RUN_ATTEMPT: '1',
    };
    return { outputFile, comments, checks, github, context, core, env, pr };
}

test('publishPerformanceReview publishes checkpoint comment and check run on valid output', async t => {
    const f = makeFixture(t);
    writeFileSync(f.outputFile, JSON.stringify({
        errors: [],
        items: [{ type: 'publish_performance_review', markdown: '**No HIGH or MEDIUM findings.**' }],
    }));
    await publishPerformanceReview(f.github, f.context, f.core, f.env);
    assert.equal(f.comments.length, 1);
    assert.match(f.comments[0].body, /<!-- ghaw-pr-performance -->/);
    assert.match(f.comments[0].body, /<!-- review-state: complete -->/);
    assert.equal(f.checks.length, 1);
    assert.equal(f.checks[0].name, 'Performance review');
    assert.equal(f.checks[0].conclusion, 'success');
});

test('publishPerformanceReview rejects stale PR head and incomplete agent output', async t => {
    const f = makeFixture(t);
    writeFileSync(f.outputFile, JSON.stringify({ errors: [], items: [] }));
    await assert.rejects(() => publishPerformanceReview(f.github, f.context, f.core, f.env), /exactly one/);

    writeFileSync(f.outputFile, JSON.stringify({
        errors: [],
        items: [{ type: 'publish_performance_review', markdown: '**Clean.**' }],
    }));
    f.github.rest.pulls.get = async () => ({ data: { ...f.pr, head: { ...f.pr.head, sha: 'c'.repeat(40) } } });
    await assert.rejects(() => publishPerformanceReview(f.github, f.context, f.core, f.env), /stale/);
});
