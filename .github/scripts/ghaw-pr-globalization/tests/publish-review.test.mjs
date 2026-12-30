import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import fs from 'node:fs';
import { createRequire } from 'node:module';
import path from 'node:path';
import test from 'node:test';
import { publishGlobalizationReview } from '../publish-review.mjs';

const lock = fs.readFileSync(new URL('../../../workflows/ghaw-pr-globalization.lock.yml', import.meta.url), 'utf8');
const report = { type: 'publish_globalization_review', body: 'No action needed.' };
const incomplete = { type: 'report_incomplete', reason: 'Missing required evidence' };

function fixture(t) {
    const root = path.resolve(`globalization-review-test-${randomUUID()}`);
    fs.mkdirSync(root);
    t.after(() => fs.rmSync(root, { force: true, recursive: true }));
    const repo = { id: 4, full_name: 'example/project' };
    const pull = { number: 2, state: 'open', draft: false,
        base: { sha: 'b'.repeat(40), ref: 'main', repo },
        head: { sha: 'a'.repeat(40), ref: 'feature/topic', repo } };
    const context = { payload: { repository: repo }, repo: { owner: 'example', repo: 'project' }, runId: 321 };
    const admission = { pull, comparisonBase: pull.base.sha, runId: 321, runAttempt: '2' };
    const env = {
        AGENT_RESULT: 'success', DETECTION_SUCCESS: 'true', ADMISSION_FILE: path.join(root, 'admission.json'),
        GH_AW_AGENT_OUTPUT: path.join(root, 'agent_output.json'), GITHUB_RUN_ATTEMPT: '2',
    };
    fs.writeFileSync(env.ADMISSION_FILE, JSON.stringify(admission));
    const label = { name: 'globalization-review' };
    const live = { ...structuredClone(pull), labels: [label] };

    return { root, pull, async replay(normalized, state = '') {
        if (normalized !== null) fs.writeFileSync(env.GH_AW_AGENT_OUTPUT, JSON.stringify(normalized));
        else fs.rmSync(env.GH_AW_AGENT_OUTPUT, { force: true });
        const writes = [];
        let reads = 0;
        const github = {
            paginate: async () => [{ event: 'labeled', label, actor: { type: 'User', login: 'owner' } }],
            rest: {
                issues: { listEventsForTimeline() {} },
                repos: { getCollaboratorPermissionLevel: async () => ({ data: { permission: 'write' } }) },
                pulls: {
                    get: async () => ({ data: ++reads === 2 && state === 'stale'
                        ? { ...live, head: { ...live.head, sha: 'c'.repeat(40) } }
                        : state === 'withdrawn' ? { ...live, labels: [] } : live }),
                    createReview: async review => {
                        writes.push(review);
                        return { data: { commit_id: review.commit_id, state: 'COMMENTED' } };
                    },
                },
            },
        };
        const pending = publishGlobalizationReview(github, context, {
            ...env, AGENT_RESULT: state === 'failed' ? 'failure' : 'success',
            DETECTION_SUCCESS: state === 'no-verdict' ? '' : 'true',
            GITHUB_RUN_ATTEMPT: state === 'wrong-attempt' ? '3' : '2',
        });
        return { pending, writes };
    } };
}

test('normalized publisher uses trusted exact-head COMMENT destination', async t => {
    const f = fixture(t);
    const { pending, writes } = await f.replay({ items: [
        { ...report, pull_number: 999, commit_id: 'c'.repeat(40), event: 'APPROVE' },
    ], errors: [] });
    await pending;
    assert.equal(writes.length, 1);
    assert.equal(writes[0].pull_number, f.pull.number);
    assert.equal(writes[0].event, 'COMMENT');
    assert.equal(writes[0].commit_id, f.pull.head.sha);
    assert.match(writes[0].body, /<!-- review-state: complete -->\n<!-- gh-aw-review-run: 321:2 -->\n\nNo action needed\.$/);
});

test('publisher never writes for bad runtime results, stale scope, or wrong attempt', async t => {
    const f = fixture(t);
    for (const [result, state] of [
        [null], [{ items: [report] }], [{ items: [report], errors: ['invalid JSON'] }],
        [{ items: [report, report], errors: [] }], [{ items: [report, incomplete], errors: [] }],
        ...['stale', 'withdrawn', 'wrong-attempt', 'failed', 'no-verdict'].map(state => [{ items: [report], errors: [] }, state]),
    ]) {
        const { pending, writes } = await f.replay(result, state);
        await assert.rejects(pending);
        assert.deepEqual(writes, []);
    }
});

test('compiled publisher requires positive detection and uses the normalized output and separate admission artifact', () => {
    const job = lock.split(/\r?\n  publish_globalization_review:\r?\n/)[1];
    assert.ok(job);
    assert.match(job, /needs\.detection\.result == 'success'/);
    assert.match(job, /DETECTION_SUCCESS: \$\{\{ needs\.detection\.outputs\.detection_success \}\}/);
    assert.match(job, /GH_AW_AGENT_OUTPUT: \$\{\{ runner\.temp \}\}\/gh-aw\/safe-jobs\/agent_output\.json/);
    assert.match(job, /name: globalization-admission-\$\{\{ github\.run_attempt \}\}/);
    assert.doesNotMatch(job, /submit_pull_request_review|id-token: write|issues: write/);
});

const setup = process.env.GH_AW_V148_SETUP_JS;
test('tagged collector and actual publisher replay', { skip: !setup }, async t => {
    const f = fixture(t);
    const config = JSON.parse(lock.match(/^ +GH_AW_SAFE_OUTPUTS_CONFIG: (".*")\r?$/m)[1]);
    const rawPath = path.join(f.root, 'raw.jsonl');
    const configPath = path.join(f.root, 'config.json');
    fs.writeFileSync(configPath, config);
    const require = createRequire(import.meta.url);
    require(path.join(setup, 'constants.cjs')).TMP_GH_AW_PATH = f.root;
    const { main } = require(path.join(setup, 'collect_ndjson_output.cjs'));
    Object.assign(process.env, {
        RUNNER_TEMP: f.root, GH_AW_SAFE_OUTPUTS: rawPath, GH_AW_SAFE_OUTPUTS_CONFIG_PATH: configPath,
    });
    const noop = { type: 'noop', message: 'A nonpublishing test acknowledgment.' };
    const probe = { type: 'noop', message: 'probe' };
    const lines = (...records) => records.map(record => JSON.stringify(record)).join('\n');
    const collect = async raw => {
        fs.rmSync(rawPath, { force: true });
        if (raw !== null) fs.writeFileSync(rawPath, raw);
        const outputs = {};
        global.core = {
            info() {}, debug() {}, error() {}, warning() {}, exportVariable() {},
            setOutput(key, value) { outputs[key] = value; },
            setFailed(error) { throw Error(error); },
        };
        await main();
        return { normalized: JSON.parse(outputs.output), outputTypes: (outputs.output_types ?? '').split(',') };
    };
    for (const [name, raw, expectedTypes, accepted, schedulesPublisher = accepted || undefined] of [
        ['complete report', lines(report), [report.type], true],
        ['repaired trailing comma', lines(report).replace(/}$/, ',}'), [report.type], true],
        ['validated noop alongside report', lines(noop, report), ['noop', report.type], true],
        ['filtered probing noop alongside report', lines(probe, report), [report.type], true],
        ['noop only', lines(noop), null, false, false],
        ['excess noops', lines(noop, noop, noop, report), null, false],
        ['missing raw output', null, null, false, false],
        ['empty raw output', '', null, false, false],
        ['blank body', lines({ ...report, body: ' ' }), null, false],
        ['invalid body type', lines({ ...report, body: 5 }), null, false],
        ['missing body', lines({ type: report.type }), null, false],
        ['explicit incomplete', lines(incomplete), null, false, false],
        ['explicit incomplete then report', lines(incomplete, report), null, false],
        ['report then explicit incomplete', lines(report, incomplete), null, false],
        ['missing-data diagnostic then report', lines({ type: 'report_missing_data', reason: 'missing' }, report), null, false],
        ['unknown type then report', lines({ type: 'unconfigured' }, report), null, false],
        ['duplicate report', lines(report, report), null, false],
        ['two distinct reports', lines(report, { ...report, body: 'Other report.' }), null, false],
        ['unparseable JSON', '{ invalid', null, false],
        ['unparseable JSON alongside report', `${lines(report)}\n{ invalid`, null, false],
    ]) await t.test(name, async () => {
        const { normalized, outputTypes } = await collect(raw);
        if (schedulesPublisher !== undefined) assert.equal(outputTypes.includes(report.type), schedulesPublisher);
        if (expectedTypes) assert.deepEqual(normalized.items.map(item => item.type), expectedTypes);
        const { pending, writes } = await f.replay(normalized);
        if (accepted) {
            await pending;
            assert.equal(writes.length, 1);
            assert.equal(writes[0].commit_id, f.pull.head.sha);
        } else {
            await assert.rejects(pending);
            assert.deepEqual(writes, []);
        }
    });
});
