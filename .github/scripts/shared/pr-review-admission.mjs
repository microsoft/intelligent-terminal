import { CI_ORIGIN_JOB, CI_ORIGIN_STEP, ciPredatesPullChange, nativeCiReference, validateCiDefinition,
    validateCiFreshness, validateCiPull, validateCiRun }
    from '../../skills/pr-security/scripts/security-review.mjs';

// Source reviewers need CI provenance, not native-build artifacts or a claim
// that native jobs ran. This also handles label events and detached workers.
export async function admitSourceReview(github, context, trustedSha, { pull, source = context.payload.workflow_run } = {}) {
    const repo = context.repo;
    const repository = context.payload.repository;
    const identity = {
        repository: `${repo.owner}/${repo.repo}`, repositoryId: repository.id,
        defaultBranch: repository.default_branch, headSha: source?.head_sha ?? pull?.head.sha,
    };
    if (!/^[0-9a-f]{40}$/.test(trustedSha) || !/^[0-9a-f]{40}$/.test(identity.headSha ?? '')) return;
    const { data: workflow } = await github.rest.actions.getWorkflow({ ...repo, workflow_id: 'pr-ci.yml' });
    if (workflow.path !== '.github/workflows/pr-ci.yml' || workflow.state !== 'active') return;
    const runs = await github.paginate(github.rest.actions.listWorkflowRuns, {
        ...repo, workflow_id: workflow.id, event: 'pull_request', head_sha: identity.headSha, per_page: 100,
    });
    const branch = source?.head_branch ?? pull?.head.ref;
    const latest = runs.filter(run => run.head_branch === branch && run.head_sha === identity.headSha &&
        run.head_repository?.id === identity.repositoryId).sort((a, b) => b.run_number - a.run_number)[0];
    if (!latest || (source && (latest.id !== source.id || latest.run_attempt !== source.run_attempt))) return;
    const { data: run } = await github.rest.actions.getWorkflowRun({ ...repo, run_id: latest.id });
    if (run.workflow_id !== workflow.id || run.status !== 'completed' || run.conclusion !== 'success') return;
    Object.assign(identity, { runId: run.id, runAttempt: latest.run_attempt });
    validateCiRun(run, identity);
    validateCiFreshness(run, runs);

    const associated = await github.paginate(github.rest.repos.listPullRequestsAssociatedWithCommit,
        { ...repo, commit_sha: run.head_sha, per_page: 100 });
    const candidates = associated.filter(pr => pr.state === 'open' && pr.head?.sha === run.head_sha &&
        pr.head?.ref === run.head_branch && pr.head?.repo?.id === identity.repositoryId &&
        pr.base?.repo?.id === identity.repositoryId && pr.base?.ref === identity.defaultBranch);
    if (candidates.length !== 1 || (pull && candidates[0].number !== pull.number)) return;
    const request = { ...repo, pull_number: candidates[0].number };
    const { data: pr } = await github.rest.pulls.get(request);
    if (pr.state !== 'open' || pr.draft !== false || pr.head?.sha !== run.head_sha) return;
    validateCiPull(pr, run, { ...identity, prNumber: request.pull_number, baseSha: pull?.base.sha });
    // A previous opening (or draft run) is not evidence for a new ready PR
    // while its new CI run has not yet been registered in the Actions API.
    const timeline = await github.paginate(github.rest.issues.listEventsForTimeline,
        { ...repo, issue_number: pr.number, per_page: 100 });
    if (ciPredatesPullChange(run, pr, timeline)) return;

    const reference = nativeCiReference(run, identity.repository);
    if (reference.ref !== `refs/pull/${pr.number}/merge`) return;
    const { data: merge } = await github.rest.git.getCommit({ ...repo, commit_sha: reference.sha });
    const base = merge.parents?.[0]?.sha;
    if (merge.sha !== reference.sha || merge.parents?.length !== 2 || merge.parents[1].sha !== run.head_sha ||
        !/^[0-9a-f]{40}$/.test(base ?? '')) return;
    const { data: comparison } = await github.rest.repos.compareCommits({ ...repo, base, head: trustedSha, per_page: 1 });
    if (!['ahead', 'identical'].includes(comparison.status)) return;
    const trees = await Promise.all([reference.sha, base].map(async tree_sha =>
        (await github.rest.git.getTree({ ...repo, tree_sha, recursive: '1' })).data));
    validateCiDefinition(...trees);
    const { data: comparisonAtHead } = await github.rest.repos.compareCommits({
        ...repo, base, head: run.head_sha, per_page: 1,
    });
    const originalBase = comparisonAtHead.merge_base_commit?.sha;
    if (!/^[0-9a-f]{40}$/.test(originalBase ?? '')) return;
    // Neither candidate edits nor the synthesized merge may replace CI policy.
    // Comparing the candidate to its merge base also detects an edit which
    // coincidentally matches a change already on the default branch.
    const candidateTrees = await Promise.all([run.head_sha, originalBase].map(async tree_sha =>
        (await github.rest.git.getTree({ ...repo, tree_sha, recursive: '1' })).data));
    validateCiDefinition(...candidateTrees);
    // A failed-jobs rerun can legitimately retain the successful scope job.
    const jobs = await github.paginate(github.rest.actions.listJobsForWorkflowRun,
        { ...repo, run_id: run.id, filter: 'all', per_page: 100 });
    const scopes = jobs.filter(job => job.name === CI_ORIGIN_JOB)
        .sort((a, b) => b.run_attempt - a.run_attempt);
    const scope = scopes[0];
    if (!scope || scope.run_id !== run.id || scope.head_sha !== run.head_sha ||
        !Number.isSafeInteger(scope.run_attempt) || scope.run_attempt < 1 || scope.run_attempt > run.run_attempt ||
        scopes[1]?.run_attempt === scope.run_attempt || scope.status !== 'completed' || scope.conclusion !== 'success' ||
        scope.steps?.filter(step => step.name === CI_ORIGIN_STEP &&
            step.status === 'completed' && step.conclusion === 'success').length !== 1) return;
    return { pr, run, timeline };
}

export async function activeGlobalizationOptIn(github, context, pr, timeline) {
    if (!pr.labels.some(label => label.name === 'globalization-review')) return false;
    timeline ??= await github.paginate(github.rest.issues.listEventsForTimeline,
        { ...context.repo, issue_number: pr.number, per_page: 100 });
    const change = timeline.findLast(event => ['labeled', 'unlabeled'].includes(event.event) &&
        event.label?.name === 'globalization-review');
    if (change?.event !== 'labeled' || !change.actor?.login || change.actor.type !== 'User') return false;
    try {
        const { data } = await github.rest.repos.getCollaboratorPermissionLevel({
            ...context.repo, username: change.actor.login,
        });
        return ['admin', 'maintain', 'write'].includes(data.permission);
    } catch (error) {
        if (error.status !== 404) throw error;
        return false;
    }
}

// The workflow is serialized per head/branch across both delivery events.
// Check the actual inference step, not review comments: a clean review can noop.
export async function globalizationAlreadyStarted(github, context, pr, runAttempt) {
    if (!Number.isSafeInteger(runAttempt) || runAttempt < 1) throw Error('Invalid Globalization run attempt.');
    for (const [workflow_id, agentJob] of [
        ['ghaw-pr-globalization-controller.yml', 'review / agent'],
        ['ghaw-pr-globalization.lock.yml', 'agent'],
    ]) {
        const runs = await github.paginate(github.rest.actions.listWorkflowRuns, {
            ...context.repo, workflow_id, created: `>=${pr.created_at}`, per_page: 100,
        });
        for (const run of runs.filter(run => run.display_title ===
            `Globalization review ${pr.head.ref} at ${pr.head.sha}`)) {
            const jobs = await github.paginate(github.rest.actions.listJobsForWorkflowRun, {
                ...context.repo, run_id: run.id, filter: 'all', per_page: 100,
            });
            if (jobs.some(job => job.name === agentJob &&
                (run.id !== context.runId || job.run_attempt < runAttempt) &&
                job.steps?.some(step => step.name === 'Execute GitHub Copilot CLI' &&
                    step.started_at && step.conclusion !== 'skipped'))) return true;
        }
    }
    return false;
}
