import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import { resolve } from 'node:path';
import test from 'node:test';

const workflows = new URL('../../workflows/', import.meta.url);
const matchedRuntime = process.env.GH_AW_V148_SETUP_JS;
const repo = { owner: 'owner', repo: 'repo' };
const repository = 'owner/repo';
const number = 17;
const head = 'a'.repeat(40);
const base = 'b'.repeat(40);
const context = { repo, runId: 31 };
const env = { EXPECTED_HEAD_SHA: head, EXPECTED_BASE_SHA: base, COMPARISON_BASE_SHA: base };

function controllerContext(domain) {
    const source = readFileSync(new URL(`ghaw-pr-${domain}-controller.yml`, workflows), 'utf8');
    const expression = /(?:aw_context:\s*|const awContext\s*=\s*)(JSON\.stringify\(\{[\s\S]*?\}\))/.exec(source)?.[1];
    assert.ok(expression, `Missing ${domain} controller dispatch context`);
    return Function('context', 'pr', 'number', 'repository', 'process', `return ${expression}`)(
        context, { number, head: { sha: head }, base: { sha: base } }, number, repository, { env });
}

for (const domain of ['accessibility', 'localization', 'performance']) {
    test(`${domain} accepts its actual bot dispatch without implicit PR checkout`, () => {
        const aw = JSON.parse(controllerContext(domain));
        assert.deepEqual(
            [aw.item_type, aw.item_number, aw.repo, aw.event_type, aw.head_sha, aw.base_sha],
            ['pull_request', number, repository, 'pull_request', head, base],
        );
        assert(!aw.actor && !aw.command_name && !aw.trigger_label);
        const lock = readFileSync(new URL(`ghaw-pr-${domain}.lock.yml`, workflows), 'utf8');
        assert.match(lock, /"compiler_version":"v1\.4\.8"/);
        const agent = /\n  agent:\r?\n([\s\S]*?)(?=\r?\n  [\w-]+:\r?\n)/.exec(lock)?.[1];
        assert.ok(agent);
        const trustedCheckout = domain === 'performance'
            ? /name: Check out the exact workflow policy revision[\s\S]*?ref: ["']?\$\{\{ github\.workflow_sha \}\}/
            : /name: Checkout repository \(gh-aw default\)[\s\S]*?ref: ["']?\$\{\{ github\.workflow_sha \}\}/;
        assert.match(agent, trustedCheckout);
        assert.doesNotMatch(agent, /name: Checkout PR branch|checkout_pr_branch\.cjs/);
    });

    test(`${domain} controller envelope reproduces prior matched helper rejection`, {
        skip: !matchedRuntime,
    }, async () => {
        const require = createRequire(import.meta.url);
        const { main } = require(resolve(matchedRuntime, 'checkout_pr_branch.cjs'));
        const failures = [];
        const outputs = {};
        const previous = Object.fromEntries(
            ['context', 'core', 'github', 'exec'].map(name => [name, globalThis[name]]),
        );
        const gitCalls = [];
        const previousPromptDir = process.env.GH_AW_PROMPTS_DIR;
        try {
            process.env.GH_AW_PROMPTS_DIR = resolve(matchedRuntime, '../md');
            globalThis.context = {
                ...context, eventName: 'workflow_dispatch', actor: 'github-actions[bot]',
                payload: {
                    repository: { id: 42, fork: false },
                    sender: { type: 'Bot', login: 'github-actions[bot]' },
                    inputs: { aw_context: controllerContext(domain) },
                },
            };
            globalThis.core = {
                info() {}, warning() {}, debug() {}, error() {}, startGroup() {}, endGroup() {},
                summary: { addRaw() { return this; }, async write() {} },
                setOutput(key, value) { outputs[key] = value; },
                setFailed(message) { failures.push(message); },
            };
            globalThis.github = { rest: { pulls: { async get() { return { data: { state: 'open' } }; } } } };
            globalThis.exec = { async getExecOutput(command, args) {
                gitCalls.push([command, args[0]]);
                return { stdout: '', stderr: '', exitCode: 0 };
            } };
            await main();
            assert.equal(outputs.checkout_pr_success, 'false');
            assert.equal(failures.length, 1);
            assert.match(failures[0], /Refusing PR checkout: unable to identify centralized workflow_dispatch/);
            assert.deepEqual(gitCalls, [['git', 'status'], ['git', 'remote'], ['git', 'branch']]);
        } finally {
            Object.assign(globalThis, previous);
            if (previousPromptDir === undefined) delete process.env.GH_AW_PROMPTS_DIR;
            else process.env.GH_AW_PROMPTS_DIR = previousPromptDir;
        }
    });
}
