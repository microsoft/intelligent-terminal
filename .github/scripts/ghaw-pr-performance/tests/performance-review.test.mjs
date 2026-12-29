import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import test from 'node:test';
import { classifyPullRequest, collectReviewReport, readReviewSummary, verifyPullRequest } from '../performance-review.mjs';

const identity = { prNumber: 42, baseSha: 'a'.repeat(40), headSha: 'b'.repeat(40) };

test('large C++ and Rust diffs stay in the source review queue', () => {
    const files = Array.from({ length: 21 }, (_, index) => ({
        filename: `src/types/file${index}.cpp`, additions: 1, deletions: 0,
    }));
    files.push({ filename: 'tools/wta/src/app.rs', additions: 2001, deletions: 0 });
    assert.equal(classifyPullRequest(files, identity).candidates.length, files.length);
});

test('source scope includes product code but not tests or documentation', () => {
    const scope = classifyPullRequest([
        'src/new/worker.cpp', 'src/renderer/atlas/shader_ps.hlsl', 'tools/wta/src/lib.rs',
        'tools/wta/Cargo.toml', 'tools/wta/src/master/tests.rs', 'doc/spec.md',
    ].map(filename => ({ filename })), identity);
    assert.deepEqual(scope.candidates.map(file => file.filename), [
        'src/new/worker.cpp', 'src/renderer/atlas/shader_ps.hlsl', 'tools/wta/src/lib.rs', 'tools/wta/Cargo.toml',
    ]);
    assert.equal(scope.applicable, true);
    assert.equal(classifyPullRequest([{ filename: 'README.md' }], identity).applicable, false);
    for (const filename of ['../src/a.cpp', 'src\\a.cpp', '/src/a.cpp', 'src/a.cpp:1'])
        assert.throws(() => classifyPullRequest([{ filename }], identity), /canonical/);
});

test('C++ test-only PRs are supporting evidence, not applicable product scope', () => {
    for (const filename of [
        'src/cascadia/LocalTests_TerminalApp/TabTests.cpp',
        'src/host/UnitTests_Host/BufferTests.cpp',
        'src/cascadia/WindowsTerminal_UIATests/Tests.cpp',
    ]) {
        const scope = classifyPullRequest([{ filename }], identity);
        assert.equal(scope.applicable, false);
        assert.deepEqual(scope.supporting, [{ filename }]);
    }
});

test('live PR verification binds immutable head, base, repository and branch identity', () => {
    const pr = { number: 42, state: 'open',
        head: { sha: identity.headSha, ref: 'topic', repo: { id: 1, full_name: 'owner/repo' } },
        base: { sha: identity.baseSha, ref: 'main', repo: { id: 1, full_name: 'owner/repo' } } };
    const expected = { ...identity, expectedBaseSha: identity.baseSha, repository: 'owner/repo',
        headRepository: 'owner/repo', headRef: 'topic', baseRef: 'main', sameRepo: 'true' };
    verifyPullRequest(pr, expected);
    for (const change of [
        value => { value.head.sha = 'c'.repeat(40); },
        value => { value.head.ref = 'other'; },
        value => { value.base.repo.full_name = 'other/repo'; },
        value => { value.head.repo.id = 2; },
        value => { delete value.head.repo.id; },
        value => { value.state = 'closed'; },
    ]) {
        const value = structuredClone(pr);
        change(value);
        assert.throws(() => verifyPullRequest(value, expected), /immutable/);
    }
});

function fixture(t) {
    const generated = path.join(process.cwd(), 'Generated Files');
    fs.mkdirSync(generated, { recursive: true });
    const root = fs.mkdtempSync(path.join(generated, 'performance-summary-'));
    t.after(() => fs.rmSync(root, { recursive: true, force: true }));
    return root;
}

test('summary transport preserves collected Markdown and bounds UTF-8 and escaped size', t => {
    const file = path.join(fixture(t), '.performance-summary.md');
    const summary = '| Severity | Disposition | Commit |\n| HIGH | Manual handoff | None |\n';
    fs.writeFileSync(file, summary);
    assert.equal(readReviewSummary(file), summary);
    fs.writeFileSync(file, '@'.repeat(24 * 1024));
    assert.equal(readReviewSummary(file).length, 24 * 1024);
    fs.writeFileSync(file, '@'.repeat(24 * 1024 + 1));
    assert.throws(() => readReviewSummary(file), /mention escaping/);
    fs.writeFileSync(file, Buffer.from([0xff]));
    assert.throws(() => readReviewSummary(file), /encoded data/);
    fs.writeFileSync(file, ' \t\r\n');
    assert.throws(() => readReviewSummary(file), /non-whitespace/);
});

test('one completed no-findings result is bound to the trusted head, not an agent head', t => {
    const destination = path.join(fixture(t), 'output');
    const markdown = '## Performance review\n\nNo actionable findings.\n';
    collectReviewReport({
        items: [{ type: 'submit_performance_report', markdown, head: 'c'.repeat(40) }], errors: [],
    }, destination, identity.headSha);
    assert.equal(readReviewSummary(path.join(destination, '.performance-summary.md')), markdown);
    assert.equal(fs.readFileSync(path.join(destination, 'review-head.txt'), 'utf8'), `${identity.headSha}\n`);
});

test('a CI-quiet Tab Search source finding survives report collection', t => {
    // Expected report for P1 from the #1564 trial, not model output or a claim
    // that the receipt measured the cost. The quadratic term is source-derived.
    const markdown = [
        '### Findings',
        '| Severity | Rule / location | Finding and impact | Disposition | Commit | Validation |',
        '| --- | --- | --- | --- | --- | --- |',
        '| MEDIUM | PERF-REPEATED-WORK; CommandPalette.cpp | Tab Search refresh adds a tab-order scan for each match. With N tabs and all matching, the position lookup adds O(N²) work on each filter refresh. High confidence in source cost; UI delay not measured. | Advice only: index current tab positions once per refresh; verify labels after reorder. | None | Source trace only |',
        '',
        '### Checks performed',
        '| Check | Scope / command | Result | Missing evidence |',
        '| --- | --- | --- | --- |',
        `| CI receipts | Run 123 attempt 1, head \`${identity.headSha}\` | C++: no applicable diagnostics in scope. Rust: skipped, no eligible inputs. | No paired analyzer baseline or UI timings. |`,
        '',
    ].join('\n');
    const destination = path.join(fixture(t), 'output');
    collectReviewReport({ items: [{ type: 'submit_performance_report', markdown }] }, destination, identity.headSha);
    assert.equal(readReviewSummary(path.join(destination, '.performance-summary.md')), markdown);
});

test('absent, incomplete or conflicting safe outputs cannot produce a performance report', t => {
    const destination = path.join(fixture(t), 'output');
    const report = { type: 'submit_performance_report', markdown: 'No actionable findings.' };
    for (const output of [{ items: [] }, { items: [{ type: 'report_incomplete' }] },
        { items: [report, report] }, { items: [report, { type: 'noop' }] },
        { items: [report], errors: ['ingestion failed'] }]) {
        assert.throws(() => collectReviewReport(output, destination, identity.headSha), /exactly one performance report/);
        assert.equal(fs.existsSync(destination), false);
    }
    assert.throws(() => collectReviewReport({ items: [{ ...report, markdown: 'x'.repeat(48 * 1024 + 1) }] },
        destination, identity.headSha), /exceeds 48 KiB/);
    assert.equal(fs.existsSync(destination), false);
});
