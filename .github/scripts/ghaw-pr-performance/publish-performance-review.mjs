import { readFileSync } from 'node:fs';
import { verifySnapshot } from '../shared/review-snapshot.mjs';
import { selectReviewComment } from '../shared/incremental-review.mjs';
import { splitReviewReport, publishReviewThreads } from '../shared/review-threads.mjs';
import { validateReviewSummary } from './performance-review.mjs';

export async function publishPerformanceReview(github, context, core, env = process.env) {
    if (env.AGENT_RESULT !== 'success' || env.DETECTION_SUCCESS !== 'true') {
        throw new Error('Performance review cannot publish without successful agent and detection.');
    }
    const outputPath = env.GH_AW_AGENT_OUTPUT;
    if (!outputPath) throw new Error('Missing normalized agent output path.');
    const output = JSON.parse(readFileSync(outputPath, 'utf8'));
    if (output.errors?.length || !Array.isArray(output.items) || output.items.length !== 1 ||
        output.items[0]?.type !== 'publish_performance_review') {
        throw new Error('Performance review did not produce exactly one complete report.');
    }
    const rawMarkdown = validateReviewSummary(output.items[0].markdown);
    const { summary: reviewSummary, findings } = splitReviewReport(rawMarkdown);
    if (!reviewSummary.trim()) throw new Error('Performance review summary is empty.');

    const admission = JSON.parse(readFileSync(env.ADMISSION_FILE, 'utf8'));
    const { pull: expected, comparisonBase, reviewMode, reviewBaseSha, ciRunId, ciRunAttempt } = admission;
    if (!/^[0-9a-f]{40}$/.test(comparisonBase ?? '') || !/^[0-9a-f]{40}$/.test(reviewBaseSha ?? '') ||
        !['full', 'delta'].includes(reviewMode)) {
        throw new Error('Invalid Performance admission metadata.');
    }

    const head = expected.head.sha;
    const prNumber = expected.number;
    const runAttempt = env.GITHUB_RUN_ATTEMPT || '1';
    const serverUrl = context.serverUrl || 'https://github.com';
    const repoFull = context.payload.repository.full_name;
    const runUrl = `${serverUrl}/${repoFull}/actions/runs/${context.runId}/attempts/${runAttempt}`;
    const scope = reviewMode === 'delta' ? 'Delta' : 'Full';
    const title = '## Performance · Review';
    const evidence = [
        '<details>',
        '<summary>Evidence and execution details</summary>',
        ciRunId ? `[Original PR CI](${serverUrl}/${repoFull}/actions/runs/${ciRunId}/attempts/${ciRunAttempt}) — passed` : '',
        `[Workflow run](${runUrl}) — success`,
        '</details>',
    ].filter(Boolean).join('\n\n');
    const summary = [
        title,
        '**Review complete.**',
        `Coverage: ${scope} · \`${reviewBaseSha.slice(0, 7)}\` → \`${head.slice(0, 7)}\` · [Workflow run](${runUrl})`,
        reviewSummary,
        evidence,
    ].join('\n\n');

    const workflow = 'ghaw-pr-performance';
    const marker = `<!-- ${workflow} -->`;
    const runMarker = `<!-- ghaw-pr-performance-run:${context.runId}:${runAttempt} -->`;
    const target = { ...context.repo, issue_number: prNumber };
    const comments = await github.paginate(github.rest.issues.listComments, { ...target, per_page: 100 });
    const reportVersion = comment => {
        if (comment?.user?.login !== 'github-actions[bot]') return null;
        const lines = (comment.body ?? '').split(/\r?\n/, 5);
        if (lines[0] !== marker && lines[0] !== '<!-- ghaw-pr-performance-report -->') return null;
        const runLine = lines[0] === marker ? lines[4] : lines[1];
        const recorded = /^<!-- ghaw-pr-performance-run:([1-9][0-9]*):([1-9][0-9]*) -->$/.exec(runLine);
        return recorded ? [BigInt(recorded[1]), BigInt(recorded[2])] : [0n, 0n];
    };
    const isNewer = version => version && (
        version[0] > BigInt(context.runId) ||
        (version[0] === BigInt(context.runId) && version[1] > BigInt(runAttempt))
    );
    if (comments.some(comment => isNewer(reportVersion(comment)))) {
        core.warning('Older Performance run skipped: a newer run already owns the Conversation report.');
        return;
    }
    const existing = selectReviewComment(comments, workflow, repoFull);

    const { data: currentPr } = await github.rest.pulls.get({ ...context.repo, pull_number: prNumber });
    verifySnapshot(currentPr, expected, context.payload.repository);

    let body = [
        marker,
        `<!-- reviewed-head: ${head} -->`,
        `<!-- comparison-base: ${comparisonBase} -->`,
        '<!-- review-state: complete -->',
        runMarker,
        summary.replaceAll('@', '@\u200b'),
    ].join('\n');
    if (body.length > 65536) throw new Error('Performance Conversation report exceeds GitHub comment limit.');

    body = await publishReviewThreads({
        github, core, workflow, body, findings, env,
        target: { ...context.repo, pull_number: prNumber },
        head, base: expected.base.sha,
    });
    if (body === null) throw new Error('PR changed before Performance checkpoint publication.');

    if (existing) {
        await github.rest.issues.updateComment({ ...context.repo, comment_id: existing.id, body });
    } else {
        await github.rest.issues.createComment({ ...target, body });
    }

    await github.rest.checks.create({
        ...context.repo,
        name: 'Performance review',
        head_sha: head,
        status: 'completed',
        conclusion: 'success',
        details_url: runUrl,
        external_id: `${context.runId}-${runAttempt}`,
        output: { title: 'Performance review run report', summary },
    });
    await core.summary.addRaw(summary).write();
}
