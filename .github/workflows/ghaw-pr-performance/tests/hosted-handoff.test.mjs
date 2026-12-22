import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import fs from 'node:fs';
import { createRequire } from 'node:module';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import test from 'node:test';

const root = fileURLToPath(new URL('../../../../', import.meta.url));
const compiled = fs.readFileSync(path.join(root, '.github/workflows/ghaw-pr-performance.lock.yml'), 'utf8');
const controller = fs.readFileSync(path.join(root, '.github/workflows/ghaw-pr-performance-controller.yml'), 'utf8');
const nativeRequire = createRequire(import.meta.url);
const digest = value => createHash('sha256').update(value).digest('hex');
const environment = process.env;

// Read the actual compiler-owned scalar, including its JSON-quoted run form.
// Fail if its shape changes rather than silently testing a copied shell body.
function namedScalar(document, name, key) {
    const lines = document.split(/\r?\n/);
    const names = lines.flatMap((line, index) => line.trim() === `name: ${name}` ||
        line.trim() === `- name: ${name}` ? [index] : []);
    assert.equal(names.length, 1, `one actual step required: ${name}`);
    for (let index = names[0] + 1; index < lines.length; index++) {
        const match = new RegExp(`^( +)${key}: (.+)$`).exec(lines[index]);
        if (!match) continue;
        if (match[2].startsWith('"')) return JSON.parse(match[2]);
        assert.ok(['|', '>'].includes(match[2]), `unsupported ${key} scalar`);
        const indent = match[1].length + 2;
        const body = [];
        for (const line of lines.slice(index + 1)) {
            if (line.trim() && line.search(/\S/) < indent) break;
            body.push(line.slice(indent));
        }
        return body.join(match[2] === '>' ? ' ' : '\n');
    }
    assert.fail(`actual ${key} missing: ${name}`);
}

function jobCondition(id) {
    const block = compiled.split(new RegExp(`^  ${id}:\\r?\\n`, 'm'))[1]?.split(/^  [\w-]+:\r?$/m)[0];
    assert.ok(block, `actual compiled job required: ${id}`);
    const lines = block.match(/^    if: >\r?\n((?:      .+\r?\n)+)/m)?.[1];
    assert.ok(lines, `actual compiled condition required: ${id}`);
    const evaluate = new Function('needs', 'cancelled', 'always', 'github',
        `return (${lines.trim().replaceAll('\n', ' ')});`);
    return (needs, cancelled, always, reviewMode = 'full') =>
        evaluate(needs, cancelled, always, { event: { inputs: { review_mode: reviewMode } } });
}

test('hosted fixture executes compiler-owned availability, collection and publication bodies', () => {
    assert.match(namedScalar(compiled, 'Record native analysis availability', 'run'), /not clean analyzer coverage/);
    assert.match(namedScalar(compiled, 'Collect agent-written summary', 'run'), /readReviewSummary/);
    assert.match(namedScalar(controller, 'Publish linked PR run report', 'script'), /execFileSync\("gh"/);
    const needs = { agent: { result: 'success' }, detection: { result: 'success' },
        native_analysis: { result: 'failure' } };
    assert.equal(jobCondition('safe_outputs')(needs, () => false), false);
    needs.native_analysis.result = 'success';
    assert.equal(jobCondition('safe_outputs')(needs, () => false), true);
    const agent = jobCondition('agent');
    const admitted = { activation: { result: 'success', outputs: { daily_ai_credits_exceeded: 'false' } },
        prepare: { result: 'success' }, native_analysis: { result: 'success' } };
    assert.equal(agent(admitted, () => false, () => true, 'full'), true);
    assert.equal(agent(admitted, () => false, () => true, 'skip'), false);
});

const phase = environment.PERFORMANCE_HOSTED_PHASE;
test('hosted Windows artifacts reach the real Linux consumer and report transport',
    { skip: !phase }, async () => {
        assert.equal(process.platform, 'linux', 'the hosted consumer must be Linux');
        assert.ok(['consume', 'publish'].includes(phase));
        const scenario = environment.PERFORMANCE_HOSTED_SCENARIO;
        assert.ok(['success', 'failure'].includes(scenario));
        const directory = path.join(environment.PERFORMANCE_HOSTED_INPUT, scenario);
        const bytes = fs.readFileSync(path.join(directory, 'native-results.json'));
        const result = JSON.parse(bytes.toString('utf8').replace(/^\uFEFF/, ''));
        assert.equal(result.runId, environment.GITHUB_RUN_ID);
        assert.equal(result.runAttempt, environment.GITHUB_RUN_ATTEMPT);
        assert.match(result.baseSha, /^[0-9a-f]{40}$/);
        assert.match(result.headSha, /^[0-9a-f]{40}$/);
        assert.equal(result.status, scenario === 'success' ? 'completed' : 'incomplete');
        const failed = result.phases.filter(item => item.exitCode !== 0);
        assert.equal(failed.length > 0, scenario === 'failure');
        if (scenario === 'failure') {
            assert.ok(failed.some(item => item.log === 'head-cpp-build.log'));
            assert.match(fs.readFileSync(path.join(directory, 'head-cpp-build.log'), 'utf8'), /error C\d+/);
        }
        const proof = { scenario, phase, workflowSha: environment.GITHUB_SHA,
            runId: environment.GITHUB_RUN_ID, runAttempt: environment.GITHUB_RUN_ATTEMPT,
            fixtureBase: result.baseSha, fixtureHead: result.headSha,
            nativeResultSha256: digest(bytes), nativeStatus: result.status,
            failedCommands: failed, realGithubWrites: false, modelInference: false };
        const evidence = environment.PERFORMANCE_HOSTED_OUTPUT;
        fs.mkdirSync(evidence, { recursive: true });
        const temporary = path.join(environment.RUNNER_TEMP, `handoff-${scenario}-${phase}`);
        fs.mkdirSync(temporary, { recursive: true });
        const markdown = `## Hosted transport fixture\n\nNative analysis: **${scenario}**.\n\n` +
            (scenario === 'failure' ? 'Manual handoff only; no proposal push.\n' : 'Read-only fixture; no proposal changes.\n');
        if (phase === 'consume') {
            const native = '/tmp/gh-aw/native-performance';
            fs.rmSync(native, { recursive: true, force: true });
            fs.cpSync(directory, native, { recursive: true });
            const availability = namedScalar(compiled, 'Record native analysis availability', 'run');
            const env = { ...environment, NATIVE_RESULT: scenario, NATIVE_SCHEDULED: 'true', RUNNER_TEMP: temporary };
            execFileSync('bash', ['-e', '-c', availability], { env, stdio: 'pipe' });
            assert.equal(digest(fs.readFileSync(path.join(native, 'native-results.json'))), digest(bytes));
            assert.equal(fs.existsSync(path.join(native, 'coverage-gap.txt')), false);
            // Actual missing-download control: the same body must expose the gap.
            fs.rmSync(path.join(native, 'native-results.json'));
            execFileSync('bash', ['-e', '-c', availability], { env, stdio: 'pipe' });
            assert.match(fs.readFileSync(path.join(native, 'coverage-gap.txt'), 'utf8'),
                /unavailable.*not clean analyzer coverage/);
            const gate = jobCondition('safe_outputs')({
                agent: { result: 'success' }, detection: { result: 'success' },
                native_analysis: { result: scenario },
            }, () => false);
            assert.equal(gate, scenario === 'success', 'failed native production must prohibit safe outputs');
            proof.sourceReviewAllowed = jobCondition('agent')({
                activation: { result: 'success', outputs: { daily_ai_credits_exceeded: 'false' } },
                prepare: { result: 'success' }, native_analysis: { result: scenario },
            }, () => false, () => true);
            assert.equal(proof.sourceReviewAllowed, true, 'native failure must not suppress source review');
            proof.safeOutputsAllowed = gate;
            proof.missingDownloadVisible = true;
            fs.mkdirSync('/tmp/gh-aw/agent', { recursive: true });
            fs.writeFileSync('/tmp/gh-aw/agent/performance-summary.md', markdown);
            fs.copyFileSync(path.join(root, '.github/workflows/ghaw-pr-performance/scripts/performance-review.mjs'),
                path.join(temporary, 'performance-trusted.mjs'));
            execFileSync('bash', ['-e', '-c', namedScalar(compiled, 'Collect agent-written summary', 'run')],
                { env, stdio: 'pipe' });
            const summary = path.join(temporary, 'performance-summary');
            assert.equal(fs.readFileSync(path.join(summary, '.performance-summary.md'), 'utf8'), markdown);
            fs.writeFileSync(path.join(summary, 'review-head.txt'), `${result.headSha}\n`);
            fs.cpSync(summary, path.join(evidence, 'summary'), { recursive: true });
            fs.appendFileSync(environment.GITHUB_OUTPUT, `head_sha=${result.headSha}\n`);
        } else {
            // Run the real publisher and its real gh artifact download; only
            // GitHub write APIs terminate at local sinks (token is read-only).
            const checks = [], comments = [], warnings = [];
            let sinkHead = result.headSha;
            const github = { rest: {
                checks: {
                    async create(value) { checks.push(value); return { data: { id: checks.length } }; },
                    async update(value) { Object.assign(checks[value.check_run_id - 1], value); },
                },
                issues: { listComments: 'comments',
                    async createComment(value) { comments.push(value); } },
                pulls: { async get() { return { data: { state: 'open', head: { sha: sinkHead },
                    base: { sha: result.baseSha, ref: 'main' } } }; } },
            }, async paginate() { return []; } };
            const core = { warning(value) { warnings.push(value); },
                summary: { addRaw() { return this; }, async write() {} } };
            const [owner, repo] = environment.GITHUB_REPOSITORY.split('/');
            const env = { ...environment, RUNNER_TEMP: temporary, GITHUB_WORKSPACE: root,
                PR_NUMBER: '1367', WORKER_RUN_ID: environment.GITHUB_RUN_ID,
                RUN_OUTCOME: scenario, WORKER_CONCLUSION: scenario,
                REVIEW_MODE: 'full', REVIEW_BASE_SHA: result.baseSha,
                EXPECTED_BASE_SHA: result.baseSha, EXPECTED_BASE_REF: 'main',
                REVIEWED_HEAD_SHA: result.headSha, COMPARISON_BASE_SHA: result.baseSha,
                CONTROLLER_RUN_URL: `${environment.GITHUB_SERVER_URL}/${environment.GITHUB_REPOSITORY}/actions/runs/${environment.GITHUB_RUN_ID}`,
                WORKER_RUN_URL: `${environment.GITHUB_SERVER_URL}/${environment.GITHUB_REPOSITORY}/actions/runs/${environment.GITHUB_RUN_ID}` };
            const publish = new (Object.getPrototypeOf(async () => {}).constructor)(
                'github', 'context', 'core', 'process', 'require',
                namedScalar(controller, 'Publish linked PR run report', 'script'));
            await publish(github, { repo: { owner, repo }, runId: Number(environment.GITHUB_RUN_ID) },
                core, { env }, nativeRequire);
            assert.equal(checks.length, 1);
            assert.equal(checks[0].conclusion, scenario);
            assert.equal(comments.length, 1);
            assert.match(comments[0].body, new RegExp(`<!-- comparison-base: ${result.baseSha} -->`));
            assert.equal(comments[0].body.includes(markdown), scenario === 'success');
            assert.match(checks[0].output.summary, scenario === 'success'
                ? /Summary delivery: \*\*completed\*\*/ : /Review incomplete .*retry/);
            assert.deepEqual(warnings, []);
            proof.reportSha256 = digest(markdown);
            proof.check = checks[0];
            proof.commentSink = comments[0];
            if (scenario === 'success') {
                // A genuine artifact-service miss must not turn into a green
                // report even when the simulated worker claimed success.
                const missing = path.join(temporary, 'missing-report');
                fs.mkdirSync(missing);
                sinkHead = '0'.repeat(40);
                await assert.rejects(publish(github,
                    { repo: { owner, repo }, runId: Number(environment.GITHUB_RUN_ID) },
                    core, { env: { ...env, RUNNER_TEMP: missing, REVIEWED_HEAD_SHA: sinkHead } },
                    nativeRequire), /report delivery requires action/);
                assert.equal(checks[1].conclusion, 'action_required');
                assert.match(checks[1].output.summary, /missing or unreadable; action required/);
                assert.ok(warnings.some(message => message.startsWith('Review summary missing or unreadable:')));
                proof.missingArtifactRejected = true;
            }
        }
        fs.writeFileSync(path.join(evidence, `${phase}-proof.json`), `${JSON.stringify(proof, null, 2)}\n`);
    });
