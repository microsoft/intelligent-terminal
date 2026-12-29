import assert from 'node:assert/strict';
import test from 'node:test';
import { activeGlobalizationOptIn, admitSourceReview, globalizationAlreadyStarted } from './pr-review-admission.mjs';

function fixture() {
    const head = 'a'.repeat(40), base = 'b'.repeat(40), merge = 'c'.repeat(40), trusted = 'd'.repeat(40);
    const originalBase = '0'.repeat(40);
    const repository = { id: 1, full_name: 'owner/repo', default_branch: 'main' };
    const repo = { owner: 'owner', repo: 'repo' };
    const workflow = { id: 3, path: '.github/workflows/pr-ci.yml', state: 'active' };
    const run = {
        id: 99, run_attempt: 2, run_number: 14, workflow_id: workflow.id,
        path: workflow.path, name: 'PR CI', event: 'pull_request', repository, head_repository: repository,
        head_branch: 'topic', head_sha: head, status: 'completed', conclusion: 'success',
        created_at: '2026-12-01T10:00:00Z',
        referenced_workflows: [{ path: `owner/repo/.github/workflows/pr-ci-native.yml@${merge}`,
            ref: 'refs/pull/42/merge', sha: merge }],
    };
    const pr = {
        number: 42, state: 'open', draft: false,
        created_at: '2026-12-01T09:00:00Z', labels: [],
        head: { sha: head, ref: 'topic', repo: repository }, base: { sha: base, ref: 'main', repo: repository },
    };
    const step = name => ({ name, status: 'completed', conclusion: 'success' });
    const scope = {
        name: 'native / performance-scope', run_id: run.id, run_attempt: run.run_attempt, head_sha: head,
        status: 'completed', conclusion: 'success',
        steps: [step('Confirm default-target CI origin'), step('Confirm builds not required')],
    };
    const jobs = [scope, ...['native / C++ build', 'native / C++ unit tests', 'native / Rust build and unit tests'].map(name =>
        ({ name, run_id: scope.run_id, run_attempt: scope.run_attempt, head_sha: head, status: 'completed', conclusion: 'skipped' }))];
    const tree = { truncated: false, tree: [workflow.path, '.github/workflows/pr-ci-native.yml'].map(path =>
        ({ path, mode: '100644', type: 'blob', sha: 'e'.repeat(40) })) };
    const context = { repo, payload: { repository, workflow_run: structuredClone(run) } };
    const f = {
        repo, workflow, run, runs: [structuredClone(run)], pr, associated: [structuredClone(pr)], timeline: [],
        jobs, scope, head, base, merge, trusted, originalBase, context, calls: [],
        permission: 'write', globalizationRuns: [], legacyGlobalizationRuns: [], globalizationJobs: new Map(),
        commit: { sha: merge, parents: [{ sha: base }, { sha: head }] },
        comparison: { status: 'ahead' },
        trees: new Map([merge, base, head, originalBase].map(sha => [sha, structuredClone(tree)])),
    };

    const paginated = new Map();
    const call = (name, respond, paginate = false) => {
        if (paginate) {
            const method = () => assert.fail(`Expected to paginate ${name}`);
            paginated.set(method, { name, respond });
            return method;
        }
        return async args => {
            f.calls.push([name, args]);
            return { data: respond(args) };
        };
    };
    const github = {
        rest: {
            actions: {
                getWorkflow: call('getWorkflow', () => f.workflow),
                listWorkflowRuns: call('listWorkflowRuns', ({ workflow_id }) => {
                    if (workflow_id === 'ghaw-pr-globalization-controller.yml') return f.globalizationRuns;
                    if (workflow_id === 'ghaw-pr-globalization.lock.yml') return f.legacyGlobalizationRuns;
                    assert.equal(workflow_id, f.workflow.id);
                    return f.runs;
                }, true),
                getWorkflowRun: call('getWorkflowRun', () => f.run),
                listJobsForWorkflowRun: call('listJobsForWorkflowRun', ({ run_id }) => {
                    if (run_id === f.run.id) return f.jobs;
                    assert.ok(f.globalizationJobs.has(run_id), 'unexpected Globalization run ID');
                    return f.globalizationJobs.get(run_id);
                }, true),
            },
            repos: {
                listPullRequestsAssociatedWithCommit: call('listPullRequestsAssociatedWithCommit', () => f.associated, true),
                compareCommits: call('compareCommits', ({ head: sha }) =>
                    sha === f.head ? { merge_base_commit: { sha: originalBase } } : f.comparison),
                getCollaboratorPermissionLevel: call('getCollaboratorPermissionLevel', () => ({ permission: f.permission })),
            },
            pulls: { get: call('getPull', () => f.pr) },
            issues: { listEventsForTimeline: call('listEventsForTimeline', () => f.timeline, true) },
            git: {
                getCommit: call('getCommit', () => f.commit),
                getTree: call('getTree', ({ tree_sha }) => f.trees.get(tree_sha)),
            },
        },
        async paginate(method, args) {
            assert.ok(paginated.has(method), 'unexpected paginated Octokit method');
            const { name, respond } = paginated.get(method);
            f.calls.push([name, args]);
            return respond(args);
        },
    };
    f.github = github;
    f.admit = options => admitSourceReview(github, context, trusted, options);
    return f;
}

test('successful no-build PR CI admits source review without requesting any artifact', async () => {
    const f = fixture();
    const { repo, head, base, merge, trusted, originalBase, run, pr, timeline } = f;
    assert.deepEqual(await f.admit(), { pr, run, timeline });
    assert.deepEqual(f.calls, [
        ['getWorkflow', { ...repo, workflow_id: 'pr-ci.yml' }],
        ['listWorkflowRuns', { ...repo, workflow_id: f.workflow.id, event: 'pull_request', head_sha: head, per_page: 100 }],
        ['getWorkflowRun', { ...repo, run_id: run.id }],
        ['listPullRequestsAssociatedWithCommit', { ...repo, commit_sha: head, per_page: 100 }],
        ['getPull', { ...repo, pull_number: pr.number }],
        ['listEventsForTimeline', { ...repo, issue_number: pr.number, per_page: 100 }],
        ['getCommit', { ...repo, commit_sha: merge }],
        ['compareCommits', { ...repo, base, head: trusted, per_page: 1 }],
        ['getTree', { ...repo, tree_sha: merge, recursive: '1' }],
        ['getTree', { ...repo, tree_sha: base, recursive: '1' }],
        ['compareCommits', { ...repo, base, head, per_page: 1 }],
        ['getTree', { ...repo, tree_sha: head, recursive: '1' }],
        ['getTree', { ...repo, tree_sha: originalBase, recursive: '1' }],
        ['listJobsForWorkflowRun', { ...repo, run_id: run.id, filter: 'all', per_page: 100 }],
    ]);
});

for (const [status, conclusion] of [['in_progress', null], ['completed', 'failure'], ['completed', 'cancelled']]) {
    test(`PR CI ${conclusion ?? status} does not admit a source review`, async () => {
        const f = fixture();
        Object.assign(f.run, { status, conclusion });
        assert.equal(await f.admit(), undefined);
        assert.deepEqual(f.calls.map(([name]) => name), ['getWorkflow', 'listWorkflowRuns', 'getWorkflowRun']);
    });
}

test('a pending newer same-head run supersedes a successful workflow event and a label request', async () => {
    const f = fixture();
    const next = { ...f.run, id: f.run.id - 1, run_number: f.run.run_number + 1, status: 'queued', conclusion: null };
    f.runs.push(next);
    f.run = next;
    assert.equal(await f.admit(), undefined);
    assert.deepEqual(f.calls.map(([name]) => name), ['getWorkflow', 'listWorkflowRuns']);

    delete f.context.payload.workflow_run;
    assert.equal(await f.admit({ pull: f.pr }), undefined);
    assert.deepEqual(f.calls.at(-1), ['getWorkflowRun', { ...f.repo, run_id: next.id }]);
});

test('a different PR using the same branch and SHA cannot reuse an earlier PR’s successful CI', async () => {
    const f = fixture();
    f.pr.number = 43;
    f.pr.created_at = '2026-12-01T10:01:00Z';
    f.associated = [structuredClone(f.pr)];
    assert.equal(await f.admit(), undefined, 'late completion is not eligible for the new PR');
    assert.equal(await f.admit({ pull: f.pr, source: null }), undefined, 'early opt-in is not eligible either');
    f.pr.created_at = f.run.created_at;
    assert.equal(await f.admit(), undefined, 'even equal timestamps cannot override the original merge ref');
    f.run.referenced_workflows[0].ref = 'refs/pull/43/merge';
    assert.equal((await f.admit()).pr.number, 43);
});

test('an older attempt cannot admit review, but the current failed-jobs rerun can retain its successful scope job', async () => {
    const f = fixture();
    f.run.run_attempt++;
    f.runs[0].run_attempt = f.run.run_attempt;
    assert.equal(await f.admit(), undefined);

    f.context.payload.workflow_run.run_attempt = f.run.run_attempt;
    assert.deepEqual(await f.admit(), { pr: f.pr, run: f.run, timeline: f.timeline });
});

test('a PR resynchronized during lookup no longer matches the successful CI head', async () => {
    const f = fixture();
    f.pr.head.sha = 'f'.repeat(40);
    assert.equal(await f.admit(), undefined);
    assert.deepEqual(f.calls.at(-1), ['getPull', { ...f.repo, pull_number: f.pr.number }]);
});

for (const event of ['reopened', 'ready_for_review']) {
    test(`a same-head PR marked ${event} must wait for new CI even when no newer run is listed`, async () => {
        const f = fixture();
        f.timeline.push({ event, created_at: '2026-12-01T10:05:00Z' });
        assert.equal(await f.admit(), undefined);
        assert.equal(f.calls.at(-1)[0], 'listEventsForTimeline');

        f.run = { ...f.run, id: f.run.id + 1, run_number: f.run.run_number + 1,
            run_attempt: 1, created_at: '2026-12-01T10:06:00Z' };
        f.runs.push(structuredClone(f.run));
        f.context.payload.workflow_run = structuredClone(f.run);
        for (const job of f.jobs) Object.assign(job, { run_id: f.run.id, run_attempt: f.run.run_attempt });
        assert.deepEqual(await f.admit(), { pr: f.pr, run: f.run, timeline: f.timeline });
    });
}

test('a fresh successful CI run can admit a label request without a workflow event', async () => {
    const f = fixture();
    delete f.context.payload.workflow_run;
    assert.deepEqual(await f.admit({ pull: f.pr }), { pr: f.pr, run: f.run, timeline: f.timeline });
});

for (const [label, change] of [
    ['fork CI', f => {
        const fork = { id: 2, full_name: 'contributor/repo' };
        for (const run of [f.context.payload.workflow_run, f.runs[0], f.run]) run.head_repository = fork;
        for (const pr of [f.associated[0], f.pr]) pr.head.repo = fork;
    }],
    ['a fork PR associated with same-repository CI', f => {
        for (const pr of [f.associated[0], f.pr]) pr.head.repo = { id: 2, full_name: 'contributor/repo' };
    }],
    ['a same-repository PR targeting a non-default branch', f => {
        for (const pr of [f.associated[0], f.pr]) pr.base.ref = 'maintenance';
    }],
]) {
    test(`${label} cannot admit source review`, async () => {
        const f = fixture();
        change(f);
        assert.equal(await f.admit(), undefined);
        assert.ok(!f.calls.some(([name]) => name === 'listJobsForWorkflowRun'));
    });
}

test('changed CI definition at the immutable merge revision fails closed', async () => {
    const f = fixture();
    f.trees.get(f.merge).tree.find(file => file.path === '.github/workflows/pr-ci-native.yml').sha = 'f'.repeat(40);
    await assert.rejects(f.admit(), /CI implementation differs/);
});

test('candidate CI changes matching the current default branch still fail closed', async () => {
    const f = fixture();
    f.trees.get(f.originalBase).tree.find(file => file.path === '.github/workflows/pr-ci-native.yml').sha = 'f'.repeat(40);
    await assert.rejects(f.admit(), /CI implementation differs/);
});

test('an immutable merge parent outside the trusted default-branch history does not admit review', async () => {
    const f = fixture();
    f.comparison.status = 'diverged';
    assert.equal(await f.admit(), undefined);
    assert.deepEqual(f.calls.at(-1), ['compareCommits', { ...f.repo, base: f.base, head: f.trusted, per_page: 1 }]);
});

test('successful CI without a successful default-target origin step does not admit review', async () => {
    const f = fixture();
    f.scope.steps[0].conclusion = 'skipped';
    assert.equal(await f.admit(), undefined);
    assert.equal(f.calls.at(-1)[0], 'listJobsForWorkflowRun');
});

const globalizationLabel = { name: 'globalization-review' };

function optIn(f, actor = { login: 'reviewer', type: 'User' }) {
    f.pr.labels = [globalizationLabel];
    f.timeline.push({ event: 'labeled', label: globalizationLabel, actor });
}

function globalizationDelivery(f, eventName, runId) {
    const payload = { repository: f.context.payload.repository };
    if (eventName === 'pull_request_target') {
        Object.assign(payload, { action: 'labeled', label: globalizationLabel, pull_request: structuredClone(f.pr) });
    } else {
        Object.assign(payload, { action: 'completed', workflow_run: structuredClone(f.run) });
    }
    return { eventName, repo: f.repo, runId, payload };
}

async function globalizationEligible(f, context, runAttempt = 1) {
    const admitted = await admitSourceReview(f.github, context, f.trusted, { pull: context.payload.pull_request });
    if (!admitted || !await activeGlobalizationOptIn(f.github, context, admitted.pr, admitted.timeline)) return false;
    return !await globalizationAlreadyStarted(f.github, context, admitted.pr, runAttempt);
}

test('label before CI waits on the pending lookup and the completion event picks up the active opt-in', async () => {
    const f = fixture();
    optIn(f);
    Object.assign(f.run, { status: 'queued', conclusion: null });
    f.runs[0] = structuredClone(f.run);
    assert.equal(await globalizationEligible(f, globalizationDelivery(f, 'pull_request_target', 100)), false);
    assert.deepEqual(f.calls.map(([name]) => name), ['getWorkflow', 'listWorkflowRuns', 'getWorkflowRun']);

    f.calls.length = 0;
    Object.assign(f.run, { status: 'completed', conclusion: 'success' });
    f.runs[0] = structuredClone(f.run);
    assert.equal(await globalizationEligible(f, globalizationDelivery(f, 'workflow_run', 101)), true);
    assert.deepEqual(f.calls.slice(-3), [
        ['getCollaboratorPermissionLevel', { ...f.repo, username: 'reviewer' }],
        ['listWorkflowRuns', { ...f.repo, workflow_id: 'ghaw-pr-globalization-controller.yml', created: `>=${f.pr.created_at}`, per_page: 100 }],
        ['listWorkflowRuns', { ...f.repo, workflow_id: 'ghaw-pr-globalization.lock.yml', created: `>=${f.pr.created_at}`, per_page: 100 }],
    ]);
});

test('CI before the label does not opt in, but the later label looks up that completed CI', async () => {
    const f = fixture();
    assert.equal(await globalizationEligible(f, globalizationDelivery(f, 'workflow_run', 100)), false);
    assert.ok(!f.calls.some(([name]) => name === 'getCollaboratorPermissionLevel'));

    f.calls.length = 0;
    optIn(f);
    assert.equal(await globalizationEligible(f, globalizationDelivery(f, 'pull_request_target', 101)), true);
    assert.deepEqual(f.calls[1], ['listWorkflowRuns', {
        ...f.repo, workflow_id: f.workflow.id, event: 'pull_request', head_sha: f.head, per_page: 100,
    }]);
});

test('a removed label is inactive even if the CI delivery sees an outdated PR labels list', async () => {
    const f = fixture();
    optIn(f);
    f.timeline.push({ event: 'unlabeled', label: globalizationLabel, actor: { login: 'reviewer', type: 'User' } });
    assert.equal(await globalizationEligible(f, globalizationDelivery(f, 'workflow_run', 100)), false);
    assert.ok(!f.calls.some(([name]) => name === 'getCollaboratorPermissionLevel'));
});

test('a re-applied label must be authorized by its latest actor, not the previous labeler or CI sender', async () => {
    const f = fixture();
    optIn(f);
    f.timeline.push({ event: 'unlabeled', label: globalizationLabel });
    optIn(f, { login: 'reader', type: 'User' });
    f.permission = 'read';
    const delivery = globalizationDelivery(f, 'workflow_run', 100);
    delivery.payload.sender = { login: 'reviewer', type: 'User' };
    assert.equal(await globalizationEligible(f, delivery), false);
    assert.deepEqual(f.calls.at(-1), ['getCollaboratorPermissionLevel', { ...f.repo, username: 'reader' }]);
});

test('publication reads fresh label history and rejects an unauthorized re-add after admission', async () => {
    const f = fixture();
    optIn(f);
    const delivery = globalizationDelivery(f, 'workflow_run', 100);
    assert.equal(await globalizationEligible(f, delivery), true);

    f.calls.length = 0;
    f.timeline.push({ event: 'unlabeled', label: globalizationLabel });
    optIn(f, { login: 'reader', type: 'User' });
    f.permission = 'read';
    assert.equal(await activeGlobalizationOptIn(f.github, delivery, f.pr), false);
    assert.deepEqual(f.calls, [
        ['listEventsForTimeline', { ...f.repo, issue_number: f.pr.number, per_page: 100 }],
        ['getCollaboratorPermissionLevel', { ...f.repo, username: 'reader' }],
    ]);
});

test('the pre-agent recheck uses the admitted CI snapshot rather than a replacement CI attempt', async () => {
    const f = fixture();
    optIn(f);
    const delivery = globalizationDelivery(f, 'pull_request_target', 100);
    const admitted = await admitSourceReview(f.github, delivery, f.trusted, { pull: delivery.payload.pull_request });
    assert.ok(admitted);
    const { id, run_attempt, head_branch, head_sha } = admitted.run;
    const snapshots = { pull: structuredClone(admitted.pr), source: { id, run_attempt, head_branch, head_sha } };
    assert.ok(await admitSourceReview(f.github, delivery, f.trusted, snapshots));

    f.run.run_attempt++;
    f.runs[0].run_attempt = f.run.run_attempt;
    assert.equal(await admitSourceReview(f.github, delivery, f.trusted, snapshots), undefined);
});

function recordGlobalizationRun(f, id, jobs, head = f.head, runs = f.globalizationRuns) {
    runs.push({ id, status: 'completed', conclusion: 'success',
        display_title: `Globalization review ${f.pr.head.ref} at ${head}` });
    f.globalizationJobs.set(id, jobs);
}

function engineJob({ runAttempt = 1, started = true } = {}) {
    return {
        name: 'review / agent', run_attempt: runAttempt,
        steps: [{
            name: 'Execute GitHub Copilot CLI',
            started_at: started ? '2026-12-01T10:06:00Z' : null,
            conclusion: started ? 'success' : 'skipped',
        }],
    };
}

test('a same-head engine start from another delivery suppresses duplication even without a review comment', async () => {
    const f = fixture();
    optIn(f);
    assert.equal(await globalizationEligible(f, globalizationDelivery(f, 'pull_request_target', 100)), true);
    recordGlobalizationRun(f, 100, [engineJob()]);

    assert.equal(await globalizationEligible(f, globalizationDelivery(f, 'workflow_run', 101)), false);
    assert.deepEqual(f.calls.at(-1), ['listJobsForWorkflowRun', { ...f.repo, run_id: 100, filter: 'all', per_page: 100 }]);
});

test('a same-head direct worker before the caller migration still suppresses duplicate inference', async () => {
    const f = fixture();
    optIn(f);
    recordGlobalizationRun(f, 100, [{ ...engineJob(), name: 'agent' }], f.head, f.legacyGlobalizationRuns);
    assert.equal(await globalizationEligible(f, globalizationDelivery(f, 'workflow_run', 101)), false);
});

test('a started engine on another head does not suppress the current delivery', async () => {
    const f = fixture();
    optIn(f);
    recordGlobalizationRun(f, 100, [engineJob()], 'f'.repeat(40));
    assert.equal(await globalizationEligible(f, globalizationDelivery(f, 'workflow_run', 101)), true);
    assert.ok(!f.calls.some(([name, args]) => name === 'listJobsForWorkflowRun' && args.run_id === 100));
});

test('a prior same-head prepare-only run or skipped engine permits a later delivery to retry', async () => {
    const f = fixture();
    optIn(f);
    recordGlobalizationRun(f, 100, [{ name: 'prepare', run_attempt: 1, steps: [] }]);
    recordGlobalizationRun(f, 101, [engineJob({ started: false })]);
    assert.equal(await globalizationEligible(f, globalizationDelivery(f, 'pull_request_target', 102)), true);
    assert.deepEqual(f.calls.filter(([name]) => name === 'listJobsForWorkflowRun').map(([, args]) => args.run_id), [
        f.run.id, 100, 101,
    ]);
});

test('the current same-run attempt is ignored, but an engine started in an earlier attempt blocks a full rerun', async () => {
    const f = fixture();
    optIn(f);
    const delivery = globalizationDelivery(f, 'workflow_run', 100);
    recordGlobalizationRun(f, 100, [engineJob({ runAttempt: 2 })]);
    assert.equal(await globalizationEligible(f, delivery, 2), true);

    f.globalizationJobs.get(100).push(engineJob());
    assert.equal(await globalizationEligible(f, delivery, 2), false);
});

test('a failed-jobs rerun retaining only the previous attempt’s engine job cannot start inference again', async () => {
    const f = fixture();
    optIn(f);
    const delivery = globalizationDelivery(f, 'workflow_run', 100);
    recordGlobalizationRun(f, 100, [
        { name: 'prepare', run_attempt: 2, steps: [] },
        engineJob({ runAttempt: 1 }),
    ]);
    assert.equal(await globalizationEligible(f, delivery, 2), false);
    assert.deepEqual(f.calls.at(-1), ['listJobsForWorkflowRun', { ...f.repo, run_id: 100, filter: 'all', per_page: 100 }]);
});
