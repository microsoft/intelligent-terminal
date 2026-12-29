import { execFileSync } from 'node:child_process';

const sha = /^[0-9a-f]{40}$/;
const workflowId = /^[a-z0-9-]+$/;

const git = (cwd, args, execute = execFileSync) => execute('git', ['--no-pager', '-c', 'core.fsmonitor=false', ...args], {
    cwd, encoding: 'utf8', stdio: ['ignore', 'pipe', 'pipe'], timeout: 30000,
    maxBuffer: 8 * 1024 * 1024, env: { ...process.env, GIT_NO_REPLACE_OBJECTS: '1' },
});

export function immutableChangedPaths(base, head, cwd, execute) {
    if (!sha.test(base) || !sha.test(head)) throw Error('Invalid review endpoints.');
    // Both sides of a rename must reach each domain's path predicate.
    return git(cwd, ['diff', '--no-ext-diff', '--no-textconv', '--name-only', '--no-renames',
        '-z', base, head, '--'], execute).split('\0').filter(Boolean);
}

// Only the workflow's own top-level marker is trusted. Legacy matches allow
// updating an older comment in place, but never authorize incremental coverage.
export function selectReviewComment(comments, workflow, repository) {
    if (!workflowId.test(workflow)) throw Error('Invalid review workflow ID.');
    return comments.filter(({ user, body }) => user?.login === 'github-actions[bot]' &&
        (body?.split(/\r?\n/, 1)[0] === `<!-- ${workflow} -->` ||
            (workflow === 'ghaw-pr-performance' && body?.startsWith('<!-- ghaw-pr-performance-report -->')) ||
            (workflow === 'ghaw-pr-architecture-design' &&
                body?.startsWith('## Architecture and design review') &&
                body.trimEnd().endsWith(`\n<!-- gh-aw-workflow-call-id: ${repository}/${workflow} -->`))))
        .sort((a, b) => b.id - a.id)[0];
}

export function decideReview({ workflow, comment, base, head, inScope = () => true, cwd }) {
    if (!workflowId.test(workflow) || !sha.test(base) || !sha.test(head)) throw Error('Invalid review identity.');
    const full = { mode: 'full', review_base_sha: base, prior_comment_id: '' };
    const [marker, reviewed, comparison, state] = (comment?.body ?? '').split(/\r?\n/, 4);
    const previous = /^<!-- reviewed-head: ([0-9a-f]{40}) -->$/.exec(reviewed)?.[1];
    if (marker !== `<!-- ${workflow} -->` || !previous || comparison !== `<!-- comparison-base: ${base} -->` ||
        state !== '<!-- review-state: complete -->') return full;

    try {
        git(cwd, ['merge-base', '--is-ancestor', previous, head]);
        const files = immutableChangedPaths(previous, head, cwd);
        return { mode: files.some(inScope) ? 'delta' : 'skip', review_base_sha: previous,
            prior_comment_id: String(comment.id) };
    } catch {
        // A shallow clone or incomplete diff must not turn into a skip.
        return full;
    }
}

// Run only in trusted admission jobs, with the supplied immutable head fetched.
export async function planReview(github, context, core, { workflow, number, base, head, inScope }) {
    const params = { ...context.repo, issue_number: Number(number), per_page: 100 };
    const comments = await github.paginate(github.rest.issues.listComments, params);
    const comment = selectReviewComment(comments, workflow, `${params.owner}/${params.repo}`);
    const plan = decideReview({ workflow, comment, base, head, inScope });
    for (const [key, value] of Object.entries(plan)) core.setOutput(key, value);
    core.info(`${workflow}: ${plan.mode} AI review from ${plan.review_base_sha}`);
    return plan;
}
