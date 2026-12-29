import assert from 'node:assert/strict';
import test from 'node:test';
import { architectureReviewPath, classifyChanges, countAreaTouches, prepareReview } from '../architecture-design-review.mjs';
import { verifySnapshot } from '../../shared/review-snapshot.mjs';

const file = (filename, additions = 0, deletions = 0) => ({ filename, additions, deletions });
const repository = { id: 123, full_name: 'example/project' };
const expected = { number: 7, state: 'open', draft: false, changed_files: 1,
    head: { sha: 'a'.repeat(40), ref: 'feature', repo: repository },
    base: { sha: 'b'.repeat(40), ref: 'main', repo: repository } };
const context = { payload: { pull_request: expected, repository }, repo: { owner: 'example', repo: 'project' } };
const comparisonBase = 'c'.repeat(40);

test('routing inventory counts each changed file once and both distinct rename areas', () => {
    const core = 'src/cascadia/TerminalCore', control = 'src/cascadia/TerminalControl';
    const rows = [
        ['M', `${core}/Input.cpp`], ['R100', `${core}/Drawing.cpp`, `${control}/Drawing.cpp`],
        ['R085', `${control}/Old.cpp`, `${control}/New.cpp`],
        ['R092', `${control}/Notes.md`, 'doc/Notes.md'], ['D', 'src/renderer/Old.cpp'],
        ['A', '.github/workflows/test.lock.yml'],
    ];
    const encode = records => `${records.flat().join('\0')}\0`;
    const inventory = countAreaTouches(encode(rows));
    assert.deepEqual(inventory, {
        changedFiles: 6, relevantFiles: 5, unmappedFiles: 2,
        areaTouches: { [control]: 3, [core]: 2, 'src/renderer': 1 },
        renameTouches: [
            { oldArea: control, newArea: control, files: 1 },
            { oldArea: control, newArea: null, files: 1 },
            { oldArea: core, newArea: control, files: 1 },
        ],
    });
    assert.deepEqual(countAreaTouches(encode(rows.toReversed())), inventory);
    assert.throws(() => countAreaTouches(encode([rows[1].slice(0, 2)])), /Invalid/);
    assert.throws(() => countAreaTouches(encode([rows[0], rows[0]])), /duplicate/);
    assert.equal(countAreaTouches('').changedFiles, 0);
});

function api(files = [file('src/core.cpp', 100)], states = [expected, expected], mergeBase = comparisonBase) {
    let reads = 0;
    const listFiles = () => { throw Error('Use pagination'); };
    return {
        rest: { pulls: { get: async request => {
            assert.equal(request.pull_number, expected.number);
            return { data: states[reads++] };
        }, listFiles },
        repos: { compareCommits: async request => {
            assert.equal(request.base, expected.base.sha);
            assert.equal(request.head, expected.head.sha);
            return { data: { merge_base_commit: { sha: mergeBase } } };
        } } },
        paginate: async (method, request) => {
            assert.equal(method, listFiles);
            assert.equal(request.per_page, 100);
            return files;
        },
    };
}

test('one-line and uncertain dependency changes route to review; support prose does not', () => {
    assert.equal(architectureReviewPath('src/core.cpp'), true);
    assert.equal(architectureReviewPath('tools/wta/Cargo.lock'), true);
    assert.equal(architectureReviewPath('doc/ORGANIZATION.md'), true);
    assert.equal(architectureReviewPath('SUPPORT.md'), false);
});

test('PR-review workflow helper changes still route after the ownership migration', () => {
    for (const helper of ['.github/scripts/shared/pr-review-admission.mjs',
        '.github/scripts/ghaw-pr-localization/verify-localization.ps1']) {
        assert.equal(architectureReviewPath(helper), true, helper);
    }
    for (const other of ['.github/scripts/maintenance/publish.mjs',
        '.github/scripts/shared-other/helper.mjs', '.github/workflows/ghaw-pr-localization.lock.yml']) {
        assert.equal(architectureReviewPath(other), false, other);
    }
});

test('count exclusions preserve declarative changes and renames across exclusion boundaries', () => {
    const ignored = ['dep/library.cpp', 'oss/library.cpp', 'vendor/library.cpp', 'node_modules/p/index.js',
        'Generated Files/report.md', 'tools/wta/Cargo.lock', 'nested/package-lock.json',
        'yarn.lock', 'pnpm-lock.yaml', 'packages.lock.json', '.github/workflows/review.lock.yml'];
    assert.equal(classifyChanges(ignored.map(name => file(name, 1000))).relevantFiles, 0);
    for (const name of ['.github/workflows/review.md', '.github/agents/reviewer.agent.md',
        '.github/skills/review/SKILL.md', 'AGENTS.md', 'docs/design.md', 'src/generated/contract.h']) {
        assert.equal(classifyChanges([file(name, 100)]).relevantFiles, 1, name);
    }
    assert.equal(classifyChanges([{ ...file('vendor/new.cpp', 100), previous_filename: 'src/old.cpp' }]).relevantFiles, 1);
    assert.equal(classifyChanges([{ ...file('vendor/new.cpp', 100), previous_filename: 'vendor/old.cpp' }]).relevantFiles, 0);
    const counted = classifyChanges([file('src/renamed.cpp'), file('src/binary.bin'), file('src/deleted.cpp', 0, 100)]);
    assert.equal(counted.relevantFiles, 3);
    assert.equal(counted.relevantLines, 100);
});

test('invalid or duplicate API counts fail instead of admitting or declaring clean', () => {
    for (const files of [[file('src/x', -1)], [file('src/x', 1.5)], [file('src/x', NaN)],
        [file('src/x'), file('src/x')], [file('src/x', Number.MAX_SAFE_INTEGER, 1)]]) {
        assert.throws(() => classifyChanges(files));
    }
});

test('live identity rejects changed repository, refs, revisions, PR state and draft', () => {
    verifySnapshot(expected, expected, repository);
    for (const mutate of [
        pr => { pr.head.sha = 'd'.repeat(40); }, pr => { pr.base.sha = 'd'.repeat(40); },
        pr => { pr.number++; }, pr => { pr.state = 'closed'; }, pr => { pr.draft = true; },
        pr => { pr.head.ref = 'other'; }, pr => { pr.base.ref = 'other'; },
        pr => { pr.head.repo.id++; }, pr => { pr.base.repo.full_name = 'other/project'; },
    ]) {
        const pr = structuredClone(expected);
        mutate(pr);
        assert.throws(() => verifySnapshot(pr, expected, repository));
    }
    assert.throws(() => verifySnapshot(expected, { ...expected, number: -1 }, repository));
    assert.throws(() => verifySnapshot(expected, { ...expected, head: { ...expected.head, sha: 'main' } }, repository));
});

test('preparation paginates API metadata and labels the actual comparison merge base', async () => {
    const files = Array.from({ length: 101 }, (_, i) => file(`src/${i}.cpp`, 1));
    const pr = { ...expected, changed_files: files.length };
    assert.deepEqual(await prepareReview(api(files, [pr, pr]), context), {
        comparisonBase, relevantLines: 101, relevantFiles: 101 });
    assert.equal((await prepareReview(api([file('src/small.cpp', 1)]), context)).relevantLines, 1);
});

test('incomplete API results, limits, failures and drift prevent review preparation', async () => {
    await assert.rejects(prepareReview(api([], [expected]), context), /Incomplete/);
    await assert.rejects(prepareReview(api([], [{ ...expected, changed_files: 3001 }]), context), /3,000/);
    await assert.rejects(prepareReview(api([], [{ ...expected, state: 'closed' }]), context), /stale/);
    await assert.rejects(prepareReview(api(undefined, [expected, { ...expected, draft: true }]), context), /draft/);
    await assert.rejects(prepareReview(api(undefined, undefined, 'main'), context), /merge base/);
    const failed = api();
    failed.paginate = async () => { throw Error('API rate limit'); };
    await assert.rejects(prepareReview(failed, context), /API rate limit/);
});
