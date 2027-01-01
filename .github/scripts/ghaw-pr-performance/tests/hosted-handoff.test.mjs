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

test('unified workflow_call controller delegates directly to compiled lockfile', () => {
    assert.match(controller, /uses: \.\/\.github\/workflows\/ghaw-pr-performance\.lock\.yml/);
    assert.doesNotMatch(controller, /createWorkflowDispatch|workflow_dispatch/);
});

test('generated worker restricts agent tools and publishes only after successful detection and review', () => {
    const dependencies = id => job(id).match(/^    needs:\r?\n((?:      - [\w-]+\r?\n)+)/m)[1]
        .trim().split(/\r?\n/).map(line => line.trim().slice(2)).sort();
    assert.deepEqual(dependencies('agent'), ['activation', 'prepare']);
    assert.deepEqual(dependencies('publish_performance_review'), ['agent', 'detection']);
    const agentJob = job('agent');
    const toolFlags = agentJob.match(/# --allow-tool .+/g);
    assert.deepEqual(toolFlags, ['# --allow-tool safeoutputs']);
    const invocation = namedScalar(compiled, 'Execute GitHub Copilot CLI', 'run');
    assert.match(invocation, /--allow-tool safeoutputs/);
    assert.doesNotMatch(invocation, /--allow-tool (?:shell|write|github)|--allow-all-tools/);
    assert.match(invocation, /performance-review:\/tmp\/gh-aw\/performance-review:ro/);
    assert.match(job('publish_performance_review'), /publishPerformanceReview/);
    assert.match(job('require_performance_publication'), /needs\.publish_performance_review\.result == 'skipped'/);
});
