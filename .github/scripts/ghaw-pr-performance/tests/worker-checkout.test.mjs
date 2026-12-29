import assert from 'node:assert/strict';
import { execFileSync, spawnSync } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import test from 'node:test';

const root = fileURLToPath(new URL('../../../../', import.meta.url));
const compiled = fs.readFileSync(path.join(root, '.github/workflows/ghaw-pr-performance.lock.yml'), 'utf8');
const agent = compiled.split(/^  agent:\r?$/m)[1]?.split(/^  [\w-]+:\r?$/m)[0];
assert.ok(agent, 'compiled agent job is required');
const steps = agent.split(/^      - /m).slice(1);
const findStep = name => steps.findIndex(step => step.split(/\r?\n/).some(line => line.trim() === `name: ${name}`));

test('the compiled agent checks out only the trusted workflow before preparing review inputs', () => {
    assert.equal(steps.some(step => step.includes('checkout_pr_branch.cjs')), false,
        'a candidate checkout would replace trusted HEAD');
    const checkout = findStep('Check out the exact workflow policy revision');
    const prepare = findStep('Prepare immutable review inputs');
    const collect = findStep('Collect verified CI performance evidence');
    assert.ok(checkout >= 0 && checkout < prepare && prepare < collect);
    assert.match(steps[checkout], /ref: \$\{\{ github\.workflow_sha \}\}/);
    assert.match(steps[checkout], /persist-credentials: false/);
    assert.equal(steps.filter(step => /uses: actions\/checkout@/.test(step)).length, 1);
});

test('the compiled preparation command uses trusted code and snapshots the candidate only as data', t => {
    const preparation = steps[findStep('Prepare immutable review inputs')];
    const scalar = preparation?.match(/^        run: (".*")\r?$/m)?.[1];
    assert.ok(scalar, 'actual compiled preparation command is required');
    const command = JSON.parse(scalar);
    const generated = path.join(root, 'Generated Files');
    fs.mkdirSync(generated, { recursive: true });
    const fixture = fs.mkdtempSync(path.join(generated, 'performance-worker-checkout-'));
    t.after(() => fs.rmSync(fixture, { recursive: true, force: true }));
    const origin = path.join(fixture, 'origin');
    const workspace = path.join(fixture, 'workspace');
    const runner = path.join(fixture, 'runner');
    for (const dir of [origin, workspace, runner]) fs.mkdirSync(dir);

    const env = {
        ...Object.fromEntries(Object.entries(process.env).filter(([key]) => !key.startsWith('GIT_'))),
        GIT_CONFIG_NOSYSTEM: '1',
        GIT_CONFIG_GLOBAL: process.platform === 'win32' ? 'NUL' : '/dev/null',
    };
    const git = (cwd, ...args) => execFileSync('git', args, { cwd, env, encoding: 'utf8' }).trim();
    const write = (file, contents) => {
        fs.mkdirSync(path.dirname(path.join(origin, file)), { recursive: true });
        fs.writeFileSync(path.join(origin, file), contents);
    };
    const helper = '.github/scripts/ghaw-pr-performance/performance-review.mjs';
    const skill = '.github/skills/performance-review/SKILL.md';
    const source = 'src/example.cpp';
    git(origin, 'init', '--quiet', '--initial-branch=main');
    const commit = message => {
        git(origin, 'add', '.');
        git(origin, '-c', 'user.name=Worker Checkout Test', '-c', 'user.email=test@example.invalid',
            'commit', '--quiet', '-m', message);
        return git(origin, 'rev-parse', 'HEAD');
    };
    write(helper, fs.readFileSync(path.join(root, helper)));
    write(skill, 'trusted skill\n');
    write(source, 'int value = 0;\n');
    const trusted = commit('Trusted workflow');
    git(origin, 'switch', '--quiet', '-c', 'candidate');
    const candidateHelper = 'process.exit(42);\n';
    write(helper, candidateHelper);
    write(skill, 'candidate skill\n');
    write(source, 'int value = 1;\n');
    const head = commit('Candidate code');

    git(workspace, 'init', '--quiet');
    git(workspace, 'remote', 'add', 'origin', '../origin');
    git(workspace, 'fetch', '--quiet', 'origin');
    const bash = process.platform === 'win32'
        ? path.resolve(git(workspace, '--exec-path'), '..', '..', '..', 'bin', 'bash.exe')
        : 'bash';
    const prepare = () => spawnSync(bash, ['--noprofile', '--norc', '-e', '-o', 'pipefail', '-c', command], {
        cwd: workspace, encoding: 'utf8', env: { ...env, PR_NUMBER: '42', BASE_SHA: trusted,
            REVIEW_BASE_SHA: trusted, HEAD_SHA: head, TRUSTED_SHA: trusted, RUNNER_TEMP: '../runner' },
    });
    const evidence = path.join(runner, 'performance-review');

    git(workspace, 'checkout', '--quiet', '--detach', head);
    const wrong = prepare();
    assert.ifError(wrong.error);
    assert.equal(wrong.status, 1, wrong.stderr);
    assert.equal(fs.existsSync(evidence), false);

    git(workspace, 'checkout', '--quiet', '--detach', trusted);
    const success = prepare();
    assert.ifError(success.error);
    assert.equal(success.status, 0, success.stderr);
    assert.equal(git(workspace, 'rev-parse', 'HEAD'), trusted);
    assert.equal(git(workspace, 'status', '--porcelain'), '');
    assert.equal(fs.readFileSync(path.join(evidence, 'SKILL.md'), 'utf8'), 'trusted skill\n');
    assert.equal(fs.readFileSync(path.join(evidence, 'head', helper), 'utf8'), candidateHelper);
    assert.equal(fs.readFileSync(path.join(evidence, 'head', source), 'utf8'), 'int value = 1;\n');
    assert.match(fs.readFileSync(path.join(evidence, 'ai-review.patch'), 'utf8'), /^\+int value = 1;$/m);
    const scope = JSON.parse(fs.readFileSync(path.join(evidence, 'performance-scope.json'), 'utf8'));
    assert.deepEqual(scope.identity, { prNumber: 42, baseSha: trusted, headSha: head });
});
