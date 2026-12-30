import assert from 'node:assert/strict';
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import { dirname, join, resolve } from 'node:path';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';

// Execute the same github-script body as the deployed publisher, including its
// real opt-in and snapshot checks, with local copies of the downloaded artifacts.
const lock = readFileSync(new URL('../../../workflows/ghaw-pr-globalization.lock.yml', import.meta.url), 'utf8')
    .replaceAll('\r\n', '\n');
function job(id) {
    const body = lock.split(`\n  ${id}:\n`)[1]?.split(/\n  \w/)[0];
    assert.ok(body, `Missing generated ${id} job`);
    return body;
}
const publisher = job('publish_globalization_review');
const publisherStep = publisher.split('      - name: Require one outcome and recheck live opt-in and PR identity\n')[1];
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
const report = { type: 'publish_globalization_review', body: 'No action needed.' };

function fixture(t, items, live = pr) {
    const dir = mkdtempSync(resolve('globalization-publication-'));
    t.after(() => rmSync(dir, { recursive: true, force: true }));
    const runnerFile = env => {
        const path = publisherStep.match(new RegExp(`^          ${env}: \\$\\{\\{ runner\\.temp \\}\\}/([^\\n]+)$`, 'm'))?.[1];
        assert.ok(path, `Missing ${env} runner path`);
        return join(dir, path);
    };
    const output = runnerFile('GH_AW_AGENT_OUTPUT');
    const admission = runnerFile('ADMISSION_FILE');
    mkdirSync(dirname(output), { recursive: true });
    mkdirSync(dirname(admission), { recursive: true });
    const original = JSON.stringify({ items, errors: [] });
    if (items) writeFileSync(output, original);
    writeFileSync(admission, JSON.stringify({
        pull: pr, comparisonBase: base.sha, runId: 123, runAttempt: '2',
    }));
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
    }, require, { env: {
        GITHUB_WORKSPACE: fileURLToPath(new URL('../../../..', import.meta.url)),
        GH_AW_AGENT_OUTPUT: output,
        ADMISSION_FILE: admission,
        AGENT_RESULT: 'success',
        DETECTION_SUCCESS: 'true',
        GITHUB_RUN_ATTEMPT: '2',
    } });
    return { run, writes, original, readOutput: () => readFileSync(output, 'utf8') };
}

test('the #1571 missing-evidence outcome fails publication and retains diagnostics', async t => {
    const { run, writes, original, readOutput } = fixture(t, [{
        type: 'report_incomplete',
        reason: 'Globalization review: required diff and snapshot evidence missing',
    }]);
    await assert.rejects(run, /Globalization review incomplete/);
    assert.deepEqual(writes, []);
    assert.equal(readOutput(), original);
});

test('a complete normalized report publishes once at the admitted head and attempt', async t => {
    const { run, writes } = fixture(t, [report]);
    await run();
    assert.equal(writes.length, 1);
    assert.equal(writes[0].pull_number, pr.number);
    assert.equal(writes[0].commit_id, head.sha);
    assert.equal(writes[0].event, 'COMMENT');
    assert.ok(writes[0].body.includes(`<!-- reviewed-head: ${head.sha} -->`));
    assert.ok(writes[0].body.includes(`<!-- comparison-base: ${base.sha} -->`));
    assert.ok(writes[0].body.includes('<!-- gh-aw-review-run: 123:2 -->'));
});

test('a complete report is not published if the head changes before the write', async t => {
    const { run, writes } = fixture(t, [report], { ...pr, head: { ...head, sha: 'c'.repeat(40) } });
    await assert.rejects(run, /PR is stale/);
    assert.deepEqual(writes, []);
});

test('a publisher without its normalized output artifact does not write a review', async t => {
    const { run, writes } = fixture(t, null);
    await assert.rejects(run, { code: 'ENOENT' });
    assert.deepEqual(writes, []);
});

test('missing or incomplete output fails a successful agent even if gh-aw skips publication or detection', () => {
    assert.match(publisher, /contains\(needs\.agent\.outputs\.output_types, 'publish_globalization_review'\)/);
    assert.match(job('agent'), /needs\.prepare\.outputs\.base != ''/);

    const guard = job('require_globalization_publication');
    const needs = guard.match(/^    needs:\n((?:      - \w+\n)+)/m)?.[1];
    assert.match(needs ?? '', /^      - agent$/m);
    assert.match(needs ?? '', /^      - publish_globalization_review$/m);
    assert.match(guard.replace(/\s+/g, ' '),
        /\$\{\{ !cancelled\(\) && needs\.agent\.result == 'success' && needs\.publish_globalization_review\.result == 'skipped' \}\}/);
    assert.doesNotMatch(guard, /needs\.detection|needs\.agent\.outputs|download-artifact/);
    assert.match(guard, /^    permissions: \{\}$/m);
    assert.match(guard, /Globalization review incomplete: no report was published\.[^\n]*\n          exit 1/);
});
