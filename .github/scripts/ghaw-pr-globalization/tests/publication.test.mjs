import assert from 'node:assert/strict';
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';

// Execute the same github-script body as the deployed publisher, including its
// real opt-in and snapshot checks. Only the API sink and artifact location are local.
const lock = readFileSync(new URL('../../../workflows/ghaw-pr-globalization.lock.yml', import.meta.url), 'utf8');
const publisherStep = lock.split('      - name: Require one outcome and recheck live opt-in and PR identity\n')[1];
assert.ok(publisherStep, 'Missing trusted publisher step');
const publisherScript = publisherStep.match(/^          script: \|\n((?: {12}[^\n]*\n)+)/m)?.[1];
assert.ok(publisherScript, 'Missing trusted publisher script');
const AsyncFunction = Object.getPrototypeOf(async function () {}).constructor;
const publish = new AsyncFunction('github', 'context', 'require', 'process', publisherScript);
const require = createRequire(import.meta.url);
const repo = { id: 1, full_name: 'example/terminal' };
const head = { sha: 'a'.repeat(40), ref: 'review', repo };
const base = { sha: 'b'.repeat(40), ref: 'main', repo };
const pr = { number: 1571, head, base, state: 'open', draft: false, labels: [{ name: 'globalization-review' }] };

function fixture(t, item, live = pr) {
    const dir = mkdtempSync(join(tmpdir(), 'globalization-publication-'));
    t.after(() => rmSync(dir, { recursive: true, force: true }));
    const output = join(dir, 'agent_output.json');
    const original = JSON.stringify({ items: [item], errors: [] });
    writeFileSync(output, original);
    const writes = [];
    let reads = 0;
    const github = {
        paginate: async () => [{ event: 'labeled', label: pr.labels[0], actor: { login: 'maintainer', type: 'User' } }],
        rest: {
            issues: { listEventsForTimeline() {} },
            repos: { getCollaboratorPermissionLevel: async () => ({ data: { permission: 'write' } }) },
            pulls: {
                get: async () => ({ data: reads++ === 0 ? pr : live }),
                createReview: async args => {
                    writes.push(args);
                    return { data: { commit_id: args.commit_id, state: 'COMMENTED' } };
                },
            },
        },
    };
    const run = () => publish(github, {
        repo: { owner: 'example', repo: 'terminal' },
        payload: { repository: repo },
        runId: 123,
    }, id => id === 'node:fs' ? {
        readFileSync: (path, ...args) => {
            assert.equal(path, '/tmp/gh-aw/agent_output.json');
            return readFileSync(output, ...args);
        },
        writeFileSync: (path, ...args) => {
            assert.equal(path, '/tmp/gh-aw/agent_output.json');
            writeFileSync(output, ...args);
        },
    } : require(id), { env: {
        GITHUB_WORKSPACE: fileURLToPath(new URL('../../../..', import.meta.url)),
        EXPECTED_PULL: JSON.stringify(pr),
        COMPARISON_BASE: base.sha,
        GITHUB_RUN_ATTEMPT: '1',
    } });
    return { run, writes, original, readOutput: () => readFileSync(output, 'utf8') };
}

test('the #1571 missing-evidence outcome fails publication and retains diagnostics', async t => {
    const { run, writes, original, readOutput } = fixture(t, {
        type: 'report_incomplete',
        reason: 'Globalization review: required diff and snapshot evidence missing',
    });
    await assert.rejects(run, /Globalization review incomplete/);
    assert.deepEqual(writes, []);
    assert.equal(readOutput(), original);
});

test('a complete report publishes once at the admitted head and is consumed', async t => {
    const { run, writes, readOutput } = fixture(t, {
        type: 'submit_pull_request_review', body: 'No action needed.',
    });
    await run();
    assert.equal(writes.length, 1);
    assert.equal(writes[0].pull_number, pr.number);
    assert.equal(writes[0].commit_id, head.sha);
    assert.equal(writes[0].event, 'COMMENT');
    assert.ok(writes[0].body.includes(`<!-- reviewed-head: ${head.sha} -->`));
    assert.ok(writes[0].body.includes('<!-- gh-aw-review-run: 123:1 -->'));
    assert.deepEqual(JSON.parse(readOutput()), { items: [] });
});

test('a complete report is not published if the head changes before the write', async t => {
    const { run, writes } = fixture(t, {
        type: 'submit_pull_request_review', body: 'No action needed.',
    }, { ...pr, head: { ...head, sha: 'c'.repeat(40) } });
    await assert.rejects(run, /PR is stale/);
    assert.deepEqual(writes, []);
});
