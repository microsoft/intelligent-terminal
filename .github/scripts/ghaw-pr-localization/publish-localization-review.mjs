import { readFileSync } from 'node:fs';
import { verifySnapshot } from '../shared/review-snapshot.mjs';
import { selectReviewComment } from '../shared/incremental-review.mjs';
import { splitReviewReport, publishReviewThreads } from '../shared/review-threads.mjs';

export async function publishLocalizationReview(github, context, core, env = process.env) {
    if (env.AGENT_RESULT !== 'success' || env.DETECTION_SUCCESS !== 'true') {
        throw new Error('Localization review cannot publish without successful agent and detection.');
    }
    const outputPath = env.GH_AW_AGENT_OUTPUT;
    if (!outputPath) throw new Error('Missing normalized agent output path.');
    const output = JSON.parse(readFileSync(outputPath, 'utf8'));
    if (output.errors?.length || !Array.isArray(output.items) || output.items.length !== 1 ||
        output.items[0]?.type !== 'publish_localization_review') {
        throw new Error('Localization did not produce exactly one complete report.');
    }
    const markdown = output.items[0].markdown;
    if (typeof markdown !== 'string' || !markdown.trim() || Buffer.byteLength(markdown, 'utf8') > 65536) {
        throw new Error('Localization summary must be non-empty Markdown at most 64 KiB.');
    }

    const admission = JSON.parse(readFileSync(env.ADMISSION_FILE, 'utf8'));
    const { pull: expected, comparisonBase, reviewMode: mode } = admission;
    if (!/^[0-9a-f]{40}$/.test(comparisonBase ?? '') || !['full', 'delta'].includes(mode)) {
        throw new Error('Invalid Localization admission metadata.');
    }

    const { summary, findings } = splitReviewReport(markdown);
    if (!summary.trim()) throw new Error('Localization summary is empty.');

    const workflow = 'ensure-localization';
    const repository = context.payload.repository.full_name;
    const prNumber = expected.number;
    const head = expected.head.sha;
    const base = expected.base.sha;
    const target = { ...context.repo, issue_number: prNumber };
    const comments = await github.paginate(github.rest.issues.listComments, { ...target, per_page: 100 });
    const existing = selectReviewComment(comments, workflow, repository);

    const { data: pr } = await github.rest.pulls.get({ ...context.repo, pull_number: prNumber });
    verifySnapshot(pr, expected, context.payload.repository);

    const runAttempt = env.GITHUB_RUN_ATTEMPT || '1';
    const runUrl = `${context.serverUrl || 'https://github.com'}/${repository}/actions/runs/${context.runId}`;
    let body = [
        `<!-- ${workflow} -->`,
        `<!-- reviewed-head: ${head} -->`,
        `<!-- comparison-base: ${comparisonBase} -->`,
        '<!-- review-state: complete -->',
        `<!-- gh-aw-review-run: ${context.runId}:${runAttempt} -->`,
        '',
        `## Localization · Review (${mode === 'delta' ? 'Delta' : 'Full'})`,
        '',
        summary.replaceAll('@', '@\u200b'),
        '',
        `Workflow: ${runUrl}`,
    ].join('\n');
    if (body.length > 65536) throw new Error('Localization comment exceeds GitHub comment limit.');

    body = await publishReviewThreads({
        github, core, workflow, body, findings, env,
        target: { ...context.repo, pull_number: prNumber },
        head, base,
    });
    if (body === null) throw new Error('PR changed before Localization checkpoint publication.');

    const { data: freshPr } = await github.rest.pulls.get({ ...context.repo, pull_number: prNumber });
    verifySnapshot(freshPr, expected, context.payload.repository);

    if (existing) {
        await github.rest.issues.updateComment({ ...context.repo, comment_id: existing.id, body });
    } else {
        await github.rest.issues.createComment({ ...target, body });
    }
    await core.summary.addRaw(summary).write();
}
