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

test('hosted worker imports and stages the Performance agent', () => {
    const profile = '.github/agents/performance.agent.md';
    const agent = job('agent');
    assert.ok(compiled.includes(`{{#runtime-import ${profile}}}`));
    assert.ok(agent.includes(`GH_AW_AGENT_FILE: "${profile}"`));
    assert.ok(agent.includes(`GH_AW_AGENT_IMPORT_SPEC: "${profile}"`));
    const role = fs.readFileSync(path.join(root, profile), 'utf8');
    assert.match(role, /^name: 'Performance'\r?$/m);
    assert.match(role, /\.github\/skills\/performance-review\/SKILL\.md/);
});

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

function job(id) {
    const block = compiled.split(new RegExp(`^  ${id}:\\r?\\n`, 'm'))[1]?.split(/^  [\w-]+:\r?$/m)[0];
    assert.ok(block, `actual compiled job required: ${id}`);
    return block;
}

function jobCondition(id) {
    const lines = job(id).match(/^    if: >\r?\n((?:      .+\r?\n)+)/m)?.[1];
    assert.ok(lines, `actual compiled condition required: ${id}`);
    const evaluate = new Function('needs', 'cancelled', 'always', 'github', 'contains',
        `return (${lines.trim().replaceAll('\n', ' ')});`);
    return (needs, cancelled, always, reviewMode = 'full') =>
        evaluate(needs, cancelled, always, { event: { inputs: { review_mode: reviewMode } } },
            (list, value) => list.includes(value));
}

test('controller budget covers source review, detection and reporting headroom', () => {
    const timeout = id => Number(job(id).match(/^    timeout-minutes: (\d+)/m)[1]);
    const critical = ['prepare', 'agent', 'detection']
        .reduce((sum, id) => sum + timeout(id), 5);
    const deadline = Number(controller.match(/const deadline = Date\.now\(\) \+ (\d+) \* 60 \* 1000/)[1]);
    const controllerBudget = Number(controller.match(/timeout-minutes: (\d+)/)[1]);
    assert.ok(deadline >= critical, 'controller must not cancel an in-budget review');
    assert.ok(controllerBudget >= deadline + 10, 'reserve linked-report delivery headroom');
});

test('generated worker restricts agent tools and only collects the report after successful detection and review', () => {
    const dependencies = id => job(id).match(/^    needs:\r?\n((?:      - [\w-]+\r?\n)+)/m)[1]
        .trim().split(/\r?\n/).map(line => line.trim().slice(2)).sort();
    assert.deepEqual(dependencies('agent'), ['activation', 'prepare']);
    assert.deepEqual(dependencies('submit_performance_report'), ['agent', 'detection']);
    const agentJob = job('agent');
    const toolFlags = agentJob.match(/# --allow-tool .+/g);
    assert.deepEqual(toolFlags, ['# --allow-tool safeoutputs']);
    const invocation = namedScalar(compiled, 'Execute GitHub Copilot CLI', 'run');
    assert.match(invocation, /--allow-tool safeoutputs/);
    assert.doesNotMatch(invocation, /--allow-tool (?:shell|write|github)|--allow-all-tools/);
    assert.match(invocation, /performance-review:\/tmp\/gh-aw\/performance-review:ro/);
    assert.match(namedScalar(compiled, 'Collect agent-written summary', 'run'), /collect-report/);
    assert.match(namedScalar(controller, 'Publish linked PR run report', 'script'), /execFileSync\("gh"/);
    const safeOutputs = jobCondition('submit_performance_report');
    const needs = { agent: { result: 'success', outputs: { output_types: ['submit_performance_report'] } },
        detection: { result: 'success', outputs: { detection_success: 'true' } } };
    assert.equal(safeOutputs(needs, () => false), true);
    assert.equal(safeOutputs(needs, () => true), false);
    for (const id of ['agent', 'detection']) {
        for (const result of ['failure', 'skipped', 'cancelled']) {
            assert.equal(safeOutputs({ ...needs, [id]: { ...needs[id], result } }, () => false), false, `${id}: ${result}`);
        }
    }
    assert.equal(safeOutputs({ ...needs, detection: { result: 'success', outputs: { detection_success: 'false' } } },
        () => false), false);
    assert.equal(safeOutputs({ ...needs, agent: { result: 'success', outputs: { output_types: ['noop'] } } },
        () => false), false);
    const agent = jobCondition('agent');
    const admitted = { activation: { result: 'success', outputs: { daily_ai_credits_exceeded: 'false' } },
        prepare: { result: 'success' } };
    assert.equal(agent(admitted, () => false, () => true, 'full'), true);
    assert.equal(agent(admitted, () => false, () => true, 'delta'), true);
    assert.equal(agent(admitted, () => false, () => true, 'skip'), false);
    assert.equal(agent({ ...admitted, prepare: { result: 'failure' } }, () => false, () => true), false);
});

const phase = environment.PERFORMANCE_HOSTED_PHASE;
test('hosted source review summary reaches the real report transport',
    { skip: !phase }, async () => {
        assert.equal(process.platform, 'linux', 'the hosted consumer must be Linux');
        assert.ok(['collect', 'publish'].includes(phase));
        const headSha = environment.GITHUB_SHA;
        assert.match(headSha, /^[0-9a-f]{40}$/);
        const evidence = environment.PERFORMANCE_HOSTED_OUTPUT;
        fs.mkdirSync(evidence, { recursive: true });
        const temporary = path.join(environment.RUNNER_TEMP, `handoff-${phase}`);
        fs.mkdirSync(temporary, { recursive: true });
        const markdown = `## Hosted transport fixture\n\nSource review for ${headSha}; no actionable findings.\n`;
        if (phase === 'collect') {
            const collected = path.join(temporary, 'agent_output.json');
            const env = { ...environment, RUNNER_TEMP: temporary, HEAD_SHA: headSha, GH_AW_AGENT_OUTPUT: collected };
            fs.writeFileSync(collected, JSON.stringify({
                items: [{ type: 'submit_performance_report', markdown }], errors: [],
            }));
            execFileSync('bash', ['-e', '-c', namedScalar(compiled, 'Collect agent-written summary', 'run')],
                { cwd: root, env, stdio: 'pipe' });
            const summary = path.join(temporary, 'performance-summary');
            assert.equal(fs.readFileSync(path.join(summary, '.performance-summary.md'), 'utf8'), markdown);
            assert.equal(fs.readFileSync(path.join(summary, 'review-head.txt'), 'utf8'), `${headSha}\n`);
            fs.cpSync(summary, path.join(evidence, 'summary'), { recursive: true });
        } else {
            // Run the real publisher and its real gh artifact download; only
            // GitHub write APIs terminate at local sinks (token is read-only).
            const scenario = environment.PERFORMANCE_HOSTED_SCENARIO;
            assert.ok(['success', 'failure'].includes(scenario));
            const baseSha = 'b'.repeat(40);
            const proof = { scenario, phase, workflowSha: headSha,
                runId: environment.GITHUB_RUN_ID, runAttempt: environment.GITHUB_RUN_ATTEMPT,
                fixtureBase: baseSha, fixtureHead: headSha, realGithubWrites: false, modelInference: false };
            const checks = [], comments = [], warnings = [];
            let sinkHead = headSha;
            const github = { rest: {
                checks: {
                    async create(value) { checks.push(value); return { data: { id: checks.length } }; },
                    async update(value) { Object.assign(checks[value.check_run_id - 1], value); },
                },
                issues: { listComments: 'comments',
                    async createComment(value) { comments.push(value); } },
                pulls: { async get() { return { data: { state: 'open', head: { sha: sinkHead },
                    base: { sha: baseSha, ref: 'main' } } }; } },
            }, async paginate() { return []; } };
            const core = { warning(value) { warnings.push(value); },
                summary: { addRaw() { return this; }, async write() {} } };
            const [owner, repo] = environment.GITHUB_REPOSITORY.split('/');
            const env = { ...environment, RUNNER_TEMP: temporary, GITHUB_WORKSPACE: root,
                PR_NUMBER: '1367', WORKER_RUN_ID: environment.GITHUB_RUN_ID,
                RUN_OUTCOME: scenario, WORKER_CONCLUSION: scenario,
                REVIEW_MODE: 'full', REVIEW_BASE_SHA: baseSha,
                EXPECTED_BASE_SHA: baseSha, EXPECTED_BASE_REF: 'main',
                REVIEWED_HEAD_SHA: headSha, COMPARISON_BASE_SHA: baseSha,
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
            assert.match(comments[0].body, new RegExp(`<!-- comparison-base: ${baseSha} -->`));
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
            fs.writeFileSync(path.join(evidence, `${phase}-proof.json`), `${JSON.stringify(proof, null, 2)}\n`);
        }
    });
