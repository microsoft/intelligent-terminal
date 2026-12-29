import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import fs from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { createRequire } from 'node:module';
import { fileURLToPath, pathToFileURL } from 'node:url';
import test from 'node:test';

const source = fs.readFileSync(new URL('../../../workflows/ghaw-pr-architecture-design.md', import.meta.url), 'utf8');
const compiled = fs.readFileSync(new URL('../../../workflows/ghaw-pr-architecture-design.lock.yml', import.meta.url), 'utf8');
const caller = fs.readFileSync(new URL('../../../workflows/ghaw-pr-architecture-design-controller.yml', import.meta.url), 'utf8');
const workspace = fileURLToPath(new URL('../../../../', import.meta.url));
const AsyncFunction = Object.getPrototypeOf(async function () {}).constructor;

function job(text, name) {
    const block = text.match(new RegExp(`^  ${name}:\\r?\\n([\\s\\S]*?)(?=^  [\\w-]+:\\r?$|^\\S|(?![\\s\\S]))`, 'm'))?.[1];
    assert.ok(block, `Missing ${name} job`);
    return block;
}

function stepScript(step) {
    const inline = step.match(/^ {10}script: (".*")\r?$/m);
    if (inline) return JSON.parse(inline[1]);
    const block = step.match(/^ {10}script: \|\r?\n((?: {12}[^\r\n]*(?:\r?\n|$))+)/m);
    assert.ok(block, 'Missing compiled github-script body');
    return block[1].replace(/^ {12}/gm, '').replaceAll('\r\n', '\n');
}

function bindPrepareOutputs(step, outputs) {
    return Object.fromEntries([...step.matchAll(/^ {10}([A-Z_0-9]+): \$\{\{ needs\.prepare\.outputs\.(\w+) \}\}\r?$/gm)]
        .map(([, env, output]) => {
            assert.ok(Object.hasOwn(outputs, output), `Missing fixture prepare output ${output}`);
            return [env, outputs[output]];
        }));
}

test('compiled dependency graph gates inference and detection before publication', () => {
    assert.match(job(compiled, 'activation'), /needs:[\s\S]*?- prepare/);
    assert.match(job(compiled, 'activation'), /needs\.prepare\.outputs\.admitted == 'true'/);
    const agent = job(compiled, 'agent');
    assert.match(agent, /needs:[\s\S]*?- prepare/);
    const condition = agent.match(/^ {4}if: >\r?\n([\s\S]*?)(?=^ {4}\S)/m)?.[1].trim();
    assert.ok(condition);
    const evaluate = new Function('needs', `return ${condition};`);
    for (const admitted of ['false', '', undefined]) {
        assert.equal(evaluate({ activation: { outputs: {} }, prepare: { outputs: { admitted } } }), false);
    }
    assert.equal(evaluate({ activation: { outputs: {} }, prepare: { outputs: { admitted: 'true' } } }), true);
    assert.equal(evaluate({ activation: { outputs: {} },
        prepare: { outputs: { admitted: 'true', mode: 'skip' } } }), false);
    assert.match(job(compiled, 'detection'), /needs\.agent\.result != 'skipped'/);
    const publisher = job(compiled, 'safe_outputs');
    assert.match(publisher, /runs-on: ubuntu-latest/);
    for (const dependency of ['agent', 'detection', 'prepare'])
        assert.match(publisher, new RegExp(`needs:[\\s\\S]*?- ${dependency}`));
    assert.doesNotMatch(publisher, /needs\.freshness/);
    const publishCondition = publisher.match(/^ {4}if: >\r?\n([\s\S]*?)(?=^ {4}\S)/m)?.[1].trim();
    assert.ok(publishCondition);
    const publish = new Function('needs', 'cancelled', `return ${publishCondition};`);
    for (const agentResult of ['success', 'failure', 'skipped', 'cancelled']) {
        for (const detection of ['success', 'failure', 'skipped']) {
            assert.equal(publish({ agent: { result: agentResult },
                detection: { result: detection, outputs: {} } }, () => false),
            agentResult === 'success' && detection === 'success');
        }
    }
});

test('the compiled deferred prompt binds the admitted PR identity and review range before inference', () => {
    const outputs = { comparison_base: 'c'.repeat(40), review_base_sha: 'b'.repeat(40),
        mode: 'delta', pr_number: '42', head: 'a'.repeat(40) };
    const activation = job(compiled, 'activation');
    const steps = job(compiled, 'agent').split(/^      - /m);
    const binding = steps.findIndex(step => step.startsWith('name: Resolve deferred prompt expressions'));
    assert.ok(binding > 0 && binding < steps.findIndex(step => step.startsWith('name: Execute GitHub Copilot CLI')));
    const environment = bindPrepareOutputs(steps[binding], outputs);
    const tokens = JSON.parse(activation.match(/deferredBindings: (\{[^\r\n]+?\}), authorExpressions:/)[1]);
    const prompt = source.slice(source.lastIndexOf('\n---') + 4).replaceAll('\r\n', '\n')
        .replace(/\$\{\{\s*(needs\.[\w.]+)\s*\}\}/g, (original, expression) => {
            const token = tokens[`GH_AW_${expression.replaceAll('.', '_').toUpperCase()}`];
            return token && environment[token.replace(/^__|__$/g, '')] || original;
        });
    assert.ok(prompt.includes(`Review PR ${outputs.pr_number} in `));
    assert.ok(prompt.includes(`comparison base \`${outputs.comparison_base}\``));
    assert.ok(prompt.includes(`reviewed head \`${outputs.head}\``));
    assert.ok(prompt.includes(`Review mode \`${outputs.mode}\`, review base\n\`${outputs.review_base_sha}\``));
    assert.doesNotMatch(prompt, /\$\{\{\s*needs\./);
});

test('trusted checkout never activates candidate configuration or adds a repair path', () => {
    assert.match(source, /roles: \[admin, maintainer, write\]/);
    for (const name of ['activation', 'agent']) {
        const checkout = job(compiled, name).split(/^      - /m).find(step => step.startsWith('name: Checkout PR branch'));
        if (!checkout) continue;
        const condition = checkout.match(/^ {8}if: \|\r?\n {10}(.+)$/m)?.[1];
        assert.ok(condition, `${name} must not implicitly check out the candidate`);
        const evaluate = new Function('github', 'fromJSON', `return Boolean(${condition});`);
        assert.equal(evaluate({ event_name: 'workflow_run', event: { workflow_run: { pull_requests: [{ number: 42 }] },
            issue: {} } }, JSON.parse), false);
    }
    assert.doesNotMatch(compiled, /ref:.*pull_request\.head/);
    assert.doesNotMatch(compiled, /ref:.*workflow_run\.(?:head_sha|head_branch)/);
    for (const id of ['prepare', 'agent', 'safe_outputs'])
        assert.match(job(compiled, id), /ref: "?\$\{\{ github\.workflow_sha \}\}"?/);
    assert.match(source, /edit: false/);
    assert.doesNotMatch(source, /push-to-pull-request-branch:|create-pull-request:|contents: write/);
    assert.match(source, /submit-pull-request-review:\r?\n {4}target: \$\{\{ needs\.prepare\.outputs\.pr_number \}\}\r?\n {4}max: 1\r?\n {4}allowed-events: \[COMMENT\]/);
    assert.match(source, /full comparison\r?\nbase and reviewed head SHAs/);
    assert.match(source, /blob\/<revision>\/<path>#L<line>/);
    assert.doesNotMatch(job(source, 'prepare'), /copilot-requests|engine:/);
});

test('hosted research prepares pinned source before inference without model shell access', () => {
    assert.match(source, /github: false/);
    assert.match(source, /bash: false/);
    assert.doesNotMatch(source, /mcp-scripts:/);
    const agent = job(compiled, 'agent');
    const recheck = agent.indexOf('name: Recheck the admitted CI attempt before inference');
    const prepare = agent.indexOf('name: Prepare the PR diff and source');
    assert.ok(recheck > 0 && recheck < prepare && prepare < agent.indexOf('name: Execute GitHub Copilot CLI'));
    assert.match(agent, /BASE: \$\{\{ needs.prepare.outputs.review_base_sha \}\}/);
    assert.match(agent, /HEAD_SHA: \$\{\{ needs.prepare.outputs.head \}\}/);
    const execution = agent.split(/^      - /m).find(step => step.startsWith('name: Execute GitHub Copilot CLI'));
    assert.doesNotMatch(execution, /--allow-all-tools|--allow-tool shell[\s(]/);
    assert.match(execution, /architecture-review:\/tmp\/gh-aw\/architecture-review:ro/);
    assert.match(execution, /--no-custom-instructions/);
});

test('source reviewers need no hosted tools locally and bind the same report tools before hosted execution', () => {
    const cases = [
        ['architecture-design', 'ghaw-pr-architecture-design', 'Architecture',
            "['read', 'search', 'safeoutputs/submit_pull_request_review', 'safeoutputs/report_incomplete']"],
        ['globalization', 'ghaw-pr-globalization', 'Globalization',
            "['read', 'search', 'safeoutputs/submit_pull_request_review', 'safeoutputs/report_incomplete']"],
    ];
    for (const [profile, workflow, label, hostedTools] of cases) {
        const load = path => fs.readFileSync(new URL(`../../../${path}`, import.meta.url), 'utf8');
        const role = load(`agents/${profile}.agent.md`);
        assert.match(role, /^tools: \['read', 'search', 'execute'\]\r?$/m);
        assert.doesNotMatch(role, /\/tmp\/gh-aw|safeoutputs\//);

        const lock = load(`workflows/${workflow}.lock.yml`);
        const agent = job(lock, 'agent');
        const adapter = agent.indexOf(`name: Bind hosted ${label} report tools`);
        assert.ok(adapter > agent.lastIndexOf('Restore inline skills'));
        const execution = agent.indexOf('name: Execute GitHub Copilot CLI');
        assert.ok(execution > adapter);
        assert.ok(agent.includes(`GH_AW_AGENT_FILE: ".github/agents/${profile}.agent.md"`));
        assert.ok(agent.slice(adapter, execution).includes(`profile=.github/agents/${profile}.agent.md`));
        assert.ok(agent.slice(adapter, execution).includes(`tools: ${hostedTools}`));
        assert.ok(agent.slice(execution).includes(`--agent ${profile} --allow-tool safeoutputs`));
    }

    const skill = fs.readFileSync(new URL('../../../skills/functional-globalization-review/SKILL.md',
        import.meta.url), 'utf8');
    assert.match(skill, /Use the caller's snapshot, diff or base and head/);
    assert.match(skill, /Source review can proceed without diagnostics/);
    assert.doesNotMatch(skill, /pr-ci-native\.yml|ciRunAttempt|\/tmp\/gh-aw/);
});

test('the compiled gate rejects failed, non-PR and fork CI events before preparation', () => {
    const condition = job(compiled, 'prepare').match(/^ {4}if: >\r?\n([\s\S]*?)(?=^ {4}\S)/m)?.[1].trim();
    assert.ok(condition);
    const format = (pattern, ...values) => pattern.replace(/\{(\d+)\}/g, (_, i) => values[i]);
    const eligible = new Function('github', 'format', `return ${condition};`);
    const common = { repository_id: 1, repository: 'owner/repo', event_name: 'workflow_run',
        sha: 'trusted', workflow_sha: 'trusted',
        workflow_ref: 'owner/repo/.github/workflows/ghaw-pr-architecture-design-controller.yml@refs/heads/main' };
    for (const [conclusion, event, id, result] of [
        ['success', 'pull_request', 1, true], ['success', 'pull_request', 2, false],
        ['success', 'push', 1, false], ['failure', 'pull_request', 1, false],
        ['cancelled', 'pull_request', 1, false], [null, 'pull_request', 1, false],
    ]) {
        assert.equal(eligible({ ...common,
            event: { repository: { default_branch: 'main' }, workflow_run: {
                conclusion, event, head_repository: { id }, head_branch: 'feature/arbitrary-topic',
            } } }, format), result);
    }
    const event = { repository: { default_branch: 'main' }, workflow_run: {
        conclusion: 'success', event: 'pull_request', head_repository: { id: 1 },
    } };
    assert.equal(eligible({ ...common, workflow_ref: common.workflow_ref.replace('@refs/heads/main', '@refs/heads/topic'), event }, format), false);
    assert.equal(eligible({ ...common, workflow_sha: 'other', event }, format), false);
});

test('compiled preparation and worker bind the same live PR and CI attempt', async t => {
    const runner = fs.mkdtempSync(path.join(tmpdir(), 'arch-ci-admission-'));
    t.after(() => fs.rmSync(runner, { recursive: true, force: true }));
    const repository = { id: 4, full_name: 'example/project', default_branch: 'main' };
    const repo = { owner: 'example', repo: 'project' };
    const head = 'a'.repeat(40), base = 'b'.repeat(40), comparisonBase = 'c'.repeat(40);
    const merge = 'd'.repeat(40), trusted = 'e'.repeat(40);
    const workflow = { id: 3, path: '.github/workflows/pr-ci.yml', state: 'active' };
    const run = { id: 7, run_attempt: 2, run_number: 8, workflow_id: workflow.id, path: workflow.path,
        name: 'PR CI', event: 'pull_request', repository, head_repository: repository, head_branch: 'topic',
        head_sha: head, status: 'completed', conclusion: 'success', created_at: '2026-12-01T10:00:00Z',
        referenced_workflows: [{ path: `${repository.full_name}/.github/workflows/pr-ci-native.yml@${merge}`,
            ref: 'refs/pull/42/merge', sha: merge }] };
    const pr = { number: 42, state: 'open', draft: false, changed_files: 1, created_at: '2026-12-01T09:00:00Z',
        head: { sha: head, ref: 'topic', repo: repository }, base: { sha: base, ref: 'main', repo: repository } };
    const delivery = () => ({ repo, eventName: 'workflow_run',
        payload: { repository, workflow_run: { ...run, pull_requests: [] } } });
    const tree = { truncated: false, tree: [workflow.path, '.github/workflows/pr-ci-native.yml'].map(path =>
        ({ path, mode: '100644', type: 'blob', sha: 'f'.repeat(40) })) };
    const scope = { name: 'native / performance-scope', run_id: run.id, run_attempt: run.run_attempt, head_sha: head,
        status: 'completed', conclusion: 'success',
        steps: [{ name: 'Confirm default-target CI origin', status: 'completed', conclusion: 'success' }] };
    const runs = [{ ...run }];
    const live = structuredClone(pr);
    let filename = 'SUPPORT.md';
    const github = {
        paginate: (method, args) => method(args),
        rest: {
            actions: {
                getWorkflow: async ({ workflow_id }) => {
                    assert.equal(workflow_id, 'pr-ci.yml');
                    return { data: workflow };
                },
                listWorkflowRuns: async ({ workflow_id, event, head_sha }) => {
                    assert.deepEqual([workflow_id, event, head_sha], [workflow.id, 'pull_request', head]);
                    return runs;
                },
                getWorkflowRun: async ({ run_id }) => {
                    assert.equal(run_id, run.id);
                    return { data: run };
                },
                listJobsForWorkflowRun: async () => [scope],
            },
            repos: {
                listPullRequestsAssociatedWithCommit: async ({ commit_sha }) => {
                    assert.equal(commit_sha, head);
                    return [pr];
                },
                compareCommits: async ({ base: from, head: to }) => {
                    assert.equal(from, base);
                    assert.ok(to === head || to === trusted);
                    return { data: { status: 'ahead', merge_base_commit: { sha: comparisonBase } } };
                },
            },
            pulls: {
                get: async ({ pull_number }) => {
                    assert.equal(pull_number, pr.number);
                    return { data: live };
                },
                listFiles: async ({ pull_number }) => {
                    assert.equal(pull_number, pr.number);
                    return [{ filename, additions: 1, deletions: 0 }];
                },
            },
            issues: { listEventsForTimeline: async () => [], listComments: async () => [] },
            git: {
                getCommit: async ({ commit_sha }) => {
                    assert.equal(commit_sha, merge);
                    return { data: { sha: merge, parents: [{ sha: base }, { sha: head }] } };
                },
                getTree: async () => ({ data: tree }),
            },
        },
    };
    const prepareStep = job(compiled, 'prepare').split(/^      - /m)
        .find(step => step.startsWith('name: Admit material immutable changes'));
    const workerStep = job(compiled, 'agent').split(/^      - /m)
        .find(step => step.includes('name: Recheck the admitted CI attempt before inference'));
    const execute = step => new AsyncFunction('github', 'context', 'process', 'require', 'core', stepScript(step));
    const require = createRequire(import.meta.url);
    const environment = { GITHUB_WORKSPACE: workspace, GITHUB_SHA: trusted, RUNNER_TEMP: runner };
    const outputs = {};
    const fetches = [];
    const prepare = () => execute(prepareStep)(github, delivery(), { env: environment },
        module => module === 'node:child_process' ? { execFileSync: (...args) => {
            if (args[1].includes('fetch')) return fetches.push(args);
            if (args[1].includes('merge-base')) return `${comparisonBase}\n`;
            if (args[1].includes('diff')) return `${filename}\0`;
            assert.fail('Unexpected Git call');
        } } : require(module),
        { setOutput: (name, value) => { outputs[name] = value; }, info() {},
            summary: { addRaw: () => ({ write: async () => {} }) } });

    live.draft = true;
    await prepare();
    assert.deepEqual(outputs, {});
    live.draft = false;
    await prepare();
    assert.deepEqual(outputs, { admitted: 'false', comparison_base: comparisonBase });
    assert.equal(fetches.length, 1);
    filename = 'src/cascadia/TerminalCore/TermDispatch.cpp';
    await prepare();
    assert.equal(outputs.admitted, 'true');
    assert.equal(outputs.head, head);
    assert.equal(outputs.pr_number, '42');
    assert.equal(outputs.mode, 'full');
    assert.equal(outputs.review_base_sha, comparisonBase);
    assert.equal(JSON.parse(outputs.pull).base.sha, base);
    assert.equal(JSON.parse(outputs.pull).head.sha, head);
    assert.equal(fetches.length, 2);
    assert.equal(fetches[1][1].at(-1), head);

    const recheck = () => execute(workerStep)(github, delivery(),
        { env: { ...environment, ...bindPrepareOutputs(workerStep, outputs) } }, require, {});
    await recheck();
    const evidence = JSON.parse(fs.readFileSync(path.join(runner, 'architecture-review', 'ci-scope.json')));
    assert.deepEqual([evidence.comparisonBase, evidence.headSha, evidence.runAttempt, evidence.payload.status],
        [comparisonBase, head, run.run_attempt, 'unavailable']);
    live.head.sha = '0'.repeat(40);
    await assert.rejects(recheck(), /requires successful PR CI for the live PR head/);
    live.head.sha = head;
    live.base.sha = '0'.repeat(40);
    await assert.rejects(recheck(), /stale, foreign or non-default-target CI pull request identity/);
    live.base.sha = base;
    live.created_at = '2026-12-01T11:00:00Z';
    await assert.rejects(recheck(), /requires successful PR CI for the live PR head/);
    live.created_at = pr.created_at;
    runs[0].run_attempt++;
    await assert.rejects(recheck(), /requires successful PR CI for the live PR head/);
});

test('evidence contains both revisions and unchanged consumers without checking out candidate instructions', () => {
    const root = fs.mkdtempSync(path.join(workspace, 'arch-evidence-'));
    const git = (...args) => execFileSync('git', ['-c', 'core.hooksPath=' +
        (process.platform === 'win32' ? 'NUL' : '/dev/null'), '-c', 'commit.gpgsign=false',
    '-c', 'core.autocrlf=false', ...args], { cwd: root, encoding: 'utf8' }).trim();
    try {
        git('init', '-q');
        git('config', 'user.name', 'Evidence Fixture');
        git('config', 'user.email', 'fixture@example.invalid');
        const put = (name, data) => fs.writeFileSync(path.join(root, name), data);
        put('changed.txt', 'before\n');
        put('consumer.txt', 'unchanged consumer\n');
        git('add', '.');
        git('commit', '-qm', 'base');
        const base = git('rev-parse', 'HEAD');
        put('changed.txt', 'after\n');
        put('AGENTS.md', 'candidate instructions\n');
        put('link.txt', 'consumer.txt');
        git('add', '.');
        git('update-index', '--cacheinfo', '120000', git('hash-object', 'link.txt'), 'link.txt');
        git('commit', '-qm', 'head');
        const head = git('rev-parse', 'HEAD');
        git('branch', 'trusted-base', base);
        const checkout = path.join(root, 'checkout');
        git('clone', '--quiet', '--depth=1', '--branch', 'trusted-base', pathToFileURL(root).href, checkout);
        const gitCore = process.platform === 'win32' ? git('--exec-path') : '';
        const bash = gitCore ? path.resolve(gitCore, '..', '..', '..', 'bin', 'bash.exe') : 'bash';
        const step = job(compiled, 'agent').split(/^      - /m)
            .find(block => block.includes('name: Prepare the PR diff and source'));
        const script = JSON.parse(step.match(/^ {8}run: (".*")\r?$/m)[1]);
        const runnerTemp = path.join(root, 'runner');
        fs.mkdirSync(runnerTemp);
        execFileSync(bash, ['-c', script], { cwd: checkout, encoding: 'utf8',
            env: { ...process.env, BASE: base, HEAD_SHA: head, RUNNER_TEMP: runnerTemp.replaceAll('\\', '/') },
            stdio: ['ignore', 'pipe', 'pipe'] });
        const evidence = path.join(runnerTemp, 'architecture-review');
        const read = (...parts) => fs.readFileSync(path.join(evidence, ...parts), 'utf8');
        assert.match(read('files.txt'), /M\tchanged\.txt/);
        assert.match(read('diff.txt'), /-before\r?\n\+after/);
        assert.equal(read('base', 'changed.txt'), 'before\n');
        assert.equal(read('head', 'changed.txt'), 'after\n');
        assert.equal(read('head', 'AGENTS.md'), 'candidate instructions\n');
        assert.equal(read('head', 'consumer.txt'), 'unchanged consumer\n');
        assert.ok(!fs.lstatSync(path.join(evidence, 'head', 'link.txt')).isSymbolicLink());
        assert.equal(read('head', 'link.txt'), 'consumer.txt');
        assert.ok(!fs.existsSync(path.join(evidence, 'head', '.git')));
        assert.equal(git('-C', checkout, 'rev-parse', '--is-shallow-repository'), 'true');
        assert.equal(git('-C', checkout, 'rev-parse', 'HEAD'), base);
        assert.ok(!fs.existsSync(path.join(checkout, 'AGENTS.md')));
    } finally {
        fs.rmSync(root, { recursive: true, force: true });
    }
});

test('selected reviewer can report insufficient evidence and the run fails visibly', () => {
    const selected = source.match(/^ {2}agent: ([\w-]+)$/m)?.[1];
    assert.ok(selected);
    const profilePath = `.github/agents/${selected}.agent.md`;
    assert.ok(compiled.includes(`GH_AW_AGENT_FILE: "${profilePath}"`));
    const profile = fs.readFileSync(new URL(`../../../agents/${selected}.agent.md`, import.meta.url), 'utf8');
    const tools = JSON.parse(profile.match(/^tools: (\[.+\])$/m)[1].replaceAll("'", '"'));
    const manifest = JSON.parse(compiled.match(/^# gh-aw-manifest: (.+)$/m)[1]);
    assert.ok(tools.includes('read'));
    assert.ok(manifest.mcp_servers.some(server => server.name === 'safeoutputs' && server.tools.includes('submit_pull_request_review')));
    assert.match(job(compiled, 'agent'), /"report_incomplete": \{/);
    assert.ok(!tools.some(tool => tool.startsWith('safeoutputs/')));
    const adapter = job(compiled, 'agent').split(/^      - /m)
        .find(step => step.includes('name: Bind hosted Architecture report tools'));
    assert.match(adapter, /'safeoutputs\/submit_pull_request_review', 'safeoutputs\/report_incomplete'/);
});

test('only completed PR CI delivers review and branch serialization cannot cancel active inference', () => {
    const trigger = compiled.match(/^on:\r?\n([\s\S]*?)(?=^\S)/m)?.[1];
    assert.match(trigger, /^ {2}workflow_call:/m);
    assert.doesNotMatch(trigger, /^ {2}(?:pull_request(?:_target)?|workflow_dispatch|workflow_run):/m);
    assert.match(caller, /^  workflow_run:\r?\n    workflows: \['PR CI'\]\r?\n    types: \[completed\]/m);
    assert.doesNotMatch(caller, /branches:|secrets: inherit/);
    const concurrency = caller.match(/^concurrency:\r?\n([\s\S]*?)(?=^\S)/m)?.[1];
    assert.ok(concurrency);
    assert.match(concurrency, /cancel-in-progress: false/);
    const group = concurrency.match(/^ {2}group: (.+)$/m)?.[1];
    assert.equal(group, 'ghaw-pr-architecture-design-${{ github.event.workflow_run.head_branch }}');
});

test('compiled inference steps isolate telemetry while native runner configuration remains available', () => {
    assert.match(compiled, /^ {2}OTEL_EXPORTER_OTLP_HEADERS:.*secrets\.GH_AW_DEFAULT_OTLP_HEADERS/m);
    for (const id of ['agent', 'detection']) {
        const inference = job(compiled, id).split(/^      - /m).find(step => step.includes('--env-all'));
        assert.ok(inference, `${id} has an inference environment`);
        for (const variable of ['OTEL_EXPORTER_OTLP_HEADERS', 'GH_AW_OTLP_ENDPOINTS', 'GH_AW_OTLP_ALL_HEADERS'])
            assert.match(inference, new RegExp(`${variable}: \\$\\{\\{ '' \\}\\}`));
    }
});

test('compiled publisher revalidates after detection and artifact setup before native mutation', () => {
    const publisher = job(compiled, 'safe_outputs');
    const steps = publisher.split(/^      - /m);
    const check = steps.findIndex(step => step.startsWith('name: Reject stale or incomplete review before publication'));
    const handler = steps.findIndex(step => step.startsWith('name: Process Safe Outputs'));
    const download = steps.findIndex(step => step.includes('uses: actions/download-artifact@'));
    assert.ok(check > download && download > 0);
    assert.ok(handler > check);
    assert.match(steps[check - 1], /uses: actions\/checkout@/);
    assert.match(steps[check - 1], /ref: \$\{\{ github\.workflow_sha \}\}/);
    assert.doesNotMatch(steps[check], /continue-on-error: true/);
    assert.doesNotMatch(steps[handler], /\b(?:always|failure|cancelled)\(\)/);
    const config = steps[handler].match(/GH_AW_SAFE_OUTPUTS_HANDLER_CONFIG: (".*")\r?$/m);
    assert.ok(config);
    const reportOutput = JSON.parse(JSON.parse(config[1])).submit_pull_request_review;
    assert.equal(reportOutput.max, 1);
    assert.equal(reportOutput.target, '${{ needs.prepare.outputs.pr_number }}');
    assert.equal(reportOutput.commit_id, '${{ needs.prepare.outputs.head }}');
    assert.deepEqual(reportOutput.allowed_events, ['COMMENT']);
    assert.match(publisher, /permissions:\r?\n {6}contents: read/);
});

test('actual publisher check rejects drift and missing or incomplete reports', async () => {
    const block = source.match(/^safe-outputs:\r?\n([\s\S]*?)(?=^\S)/m)?.[1];
    const script = block?.match(/script: \|\r?\n((?: {10}[^\r\n]*(?:\r?\n|$))+)/)?.[1].split(/\r?\n/)
        .map(line => line.slice(10)).join('\n');
    assert.ok(script);
    const step = job(compiled, 'safe_outputs').split(/^      - /m)
        .find(step => step.startsWith('name: Reject stale or incomplete review before publication'));
    assert.equal(stepScript(step).trim(), script.trim());
    const execute = new AsyncFunction('github', 'context', 'process', 'require', 'core', stepScript(step));
    const repo = { id: 4, full_name: 'example/project' };
    const expected = { number: 2, state: 'open', draft: false,
        base: { sha: 'b'.repeat(40), ref: 'main', repo },
        head: { sha: 'a'.repeat(40), ref: 'feature', repo } };
    const context = { eventName: 'workflow_run', payload: { workflow_run: { head_sha: expected.head.sha, pull_requests: [] },
        repository: repo }, repo: { owner: 'example', repo: 'project' }, serverUrl: 'https://github.com', runId: 321 };
    const require = createRequire(import.meta.url);
    for (const mutation of [null, 'existing', 'head', 'base', 'closed', 'draft', 'fork', 'incomplete', 'missing', 'mixed', 'errors']) {
        const pr = structuredClone(expected);
        if (mutation === 'head') pr.head.sha = 'c'.repeat(40);
        if (mutation === 'base') pr.base.sha = 'c'.repeat(40);
        if (mutation === 'closed') pr.state = 'closed';
        if (mutation === 'draft') pr.draft = true;
        if (mutation === 'fork') pr.head.repo = { id: 5, full_name: 'fork/project' };
        const published = [];
        const github = { paginate: async (method, request) => {
            assert.equal(method, github.rest.issues.listComments);
            assert.deepEqual(request, { ...context.repo, issue_number: expected.number, per_page: 100 });
            return mutation === 'existing' ? [{
                id: 100, user: { login: 'github-actions[bot]' }, body: '<!-- ghaw-pr-architecture-design -->',
            }] : [];
        }, rest: { issues: {
            listComments() {},
            createComment: request => published.push(request),
            updateComment: request => published.push(request),
        }, pulls: { get: async request => {
            assert.deepEqual(request, { ...context.repo, pull_number: expected.number });
            return { data: pr };
        } } } };
        const mode = mutation === 'existing' ? 'delta' : 'full';
        const environment = { env: { GITHUB_WORKSPACE: workspace, ...bindPrepareOutputs(step, {
            comparison_base: expected.base.sha, mode, pull: JSON.stringify(expected),
        }) } };
        const report = { type: 'submit_pull_request_review', body: '⚠️ Action needed: 2 LOW\n\n| Severity | Location |' };
        const incomplete = { type: 'report_incomplete', reason: 'Source unavailable' };
        const items = mutation === 'incomplete' ? [incomplete] : mutation === 'missing' ? [] :
            mutation === 'mixed' ? [report, incomplete] : [report];
        let consumed = false;
        const read = module => module === 'node:fs' ? { readFileSync: () => JSON.stringify({ items, errors: mutation === 'errors' ? ['invalid output'] : [] }),
            writeFileSync: (_, data) => { consumed = JSON.parse(data).items.length === 0; } } :
            require(module);
        const publishAfterDetection = () => execute(github, context, environment, read, {});
        if (mutation && mutation !== 'existing') {
            await assert.rejects(publishAfterDetection(), /stale|complete report/);
            assert.deepEqual(published, []);
            assert.equal(consumed, false);
        } else {
            await publishAfterDetection();
            assert.equal(published.length, 1);
            assert.equal(published[0].comment_id, mutation === 'existing' ? 100 : undefined);
            assert.equal(published[0].issue_number, mutation === 'existing' ? undefined : expected.number);
            assert.ok(published[0].body.includes(`\n\n## Architecture and design · Review (${mode === 'delta' ? 'Delta' : 'Full'})\n\n${report.body}\n\nWorkflow: https://github.com/example/project/actions/runs/321`));
            assert.match(published[0].body, new RegExp(`^<!-- ghaw-pr-architecture-design -->\\n<!-- reviewed-head: ${expected.head.sha} -->\\n<!-- comparison-base: ${expected.base.sha} -->\\n<!-- review-state: complete -->`));
            assert.equal(consumed, true);
        }
    }
});

test('Globalization publishes an exact-head no-action review only for a complete admitted result', async () => {
    const lock = fs.readFileSync(new URL('../../../workflows/ghaw-pr-globalization.lock.yml', import.meta.url), 'utf8');
    const step = job(lock, 'safe_outputs').split(/^      - /m)
        .find(item => item.startsWith('name: Require one outcome and recheck live opt-in and PR identity'));
    const execute = new AsyncFunction('github', 'context', 'process', 'require', stepScript(step));
    const repo = { id: 4, full_name: 'example/project' };
    const expected = { number: 2, state: 'open', draft: false,
        base: { sha: 'b'.repeat(40), ref: 'main', repo },
        head: { sha: 'a'.repeat(40), ref: 'feature', repo } };
    const context = { payload: { repository: repo }, repo: { owner: 'example', repo: 'project' }, runId: 321 };
    const require = createRequire(import.meta.url);
    for (const state of ['clean', 'stale', 'late-stale', 'withdrawn', 'missing', 'incomplete']) {
        const pr = { ...structuredClone(expected), labels: state === 'withdrawn' ? [] : [{ name: 'globalization-review' }] };
        if (state === 'stale') pr.head.sha = 'c'.repeat(40);
        const writes = [];
        let snapshotRead = 0;
        const github = {
            paginate: async () => [{ event: 'labeled', label: { name: 'globalization-review' }, actor: { type: 'User', login: 'owner' } }],
            rest: {
                issues: { listEventsForTimeline() {} },
                repos: { getCollaboratorPermissionLevel: async () => ({ data: { permission: 'write' } }) },
                pulls: {
                    get: async () => ({ data: ++snapshotRead > 1 && state === 'late-stale'
                        ? { ...pr, head: { ...pr.head, sha: 'c'.repeat(40) } } : pr }),
                    createReview: async review => {
                        writes.push(review);
                        return { data: { commit_id: review.commit_id, state: 'COMMENTED' } };
                    },
                },
            },
        };
        const environment = { env: { GITHUB_WORKSPACE: workspace, EXPECTED_PULL: JSON.stringify(expected),
            COMPARISON_BASE: expected.base.sha, GITHUB_RUN_ATTEMPT: '2' } };
        const items = state === 'missing' ? [] : state === 'incomplete' ? [{ type: 'report_incomplete' }] :
            [{ type: 'submit_pull_request_review', body: 'No action needed.' }];
        const read = module => module === 'node:fs' ? { readFileSync: () => JSON.stringify({ items }), writeFileSync() {} } : require(module);
        const pending = execute(github, context, environment, read);
        if (state === 'clean' || state === 'incomplete') await pending;
        else await assert.rejects(pending, /stale|opt-in|Missing Globalization/);
        if (state === 'clean') {
            assert.equal(writes.length, 1);
            assert.equal(writes[0].event, 'COMMENT');
            assert.equal(writes[0].commit_id, expected.head.sha);
            assert.match(writes[0].body, /<!-- review-state: complete -->\n<!-- gh-aw-review-run: 321:2 -->\n\nNo action needed\.$/);
        } else {
            assert.deepEqual(writes, []);
        }
    }
});
