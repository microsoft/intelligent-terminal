import { readFileSync } from 'node:fs';
import { activeGlobalizationOptIn } from '../shared/pr-review-admission.mjs';
import { verifySnapshot } from '../shared/review-snapshot.mjs';

export async function publishGlobalizationReview(github, context, env) {
    if (env.AGENT_RESULT !== 'success') throw Error('Globalization agent did not complete successfully.');
    if (env.DETECTION_SUCCESS !== 'true') throw Error('Globalization review requires a positive detection result.');
    const { items, errors } = JSON.parse(readFileSync(env.GH_AW_AGENT_OUTPUT, 'utf8'));
    if (!Array.isArray(errors) || errors.length || !Array.isArray(items))
        throw Error('Globalization review incomplete: invalid normalized output.');
    const outcomes = items.filter(item => item?.type !== 'noop');
    if (outcomes.length !== 1 || outcomes[0]?.type !== 'publish_globalization_review' ||
        typeof outcomes[0].body !== 'string' || !outcomes[0].body.trim())
        throw Error('Globalization review incomplete: expected exactly one complete report.');

    const { pull: expected, comparisonBase, runId, runAttempt } = JSON.parse(readFileSync(env.ADMISSION_FILE, 'utf8'));
    if (!/^[0-9a-f]{40}$/.test(comparisonBase ?? '') || !/^[1-9]\d*$/.test(runAttempt ?? '') ||
        runAttempt !== env.GITHUB_RUN_ATTEMPT || runId !== context.runId)
        throw Error('Missing admitted comparison base or review attempt.');
    const target = { ...context.repo, pull_number: expected.number };
    const read = async () => (await github.rest.pulls.get(target)).data;
    const repository = context.payload.repository;
    const pr = await read();
    verifySnapshot(pr, expected, repository);
    if (!await activeGlobalizationOptIn(github, context, pr)) throw Error('PR opt-in withdrawn or unauthorized.');
    const body = [
        '<!-- ghaw-pr-globalization -->',
        `<!-- reviewed-head: ${expected.head.sha} -->`,
        `<!-- comparison-base: ${comparisonBase} -->`,
        '<!-- review-state: complete -->',
        `<!-- gh-aw-review-run: ${context.runId}:${env.GITHUB_RUN_ATTEMPT} -->`,
        '', outcomes[0].body,
    ].join('\n');
    const live = await read();
    verifySnapshot(live, expected, repository);
    if (!live.labels.some(label => label.name === 'globalization-review'))
        throw Error('PR opt-in withdrawn before publication.');
    const { data: review } = await github.rest.pulls.createReview({
        ...target, commit_id: expected.head.sha, event: 'COMMENT', body,
    });
    if (review.commit_id !== expected.head.sha || review.state !== 'COMMENTED')
        throw Error('Globalization report readback did not match the reviewed head.');
}
