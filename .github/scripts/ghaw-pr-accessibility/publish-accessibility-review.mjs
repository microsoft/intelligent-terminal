import { readFileSync } from 'node:fs';
import { verifySnapshot } from '../shared/review-snapshot.mjs';
import { admitSourceReview } from '../shared/pr-review-admission.mjs';
import { selectReviewComment } from '../shared/incremental-review.mjs';
import { splitReviewReport, publishReviewThreads } from '../shared/review-threads.mjs';
import { verifyCiSecurity } from '../../skills/pr-security/scripts/security-review.mjs';

function validateNativeChecks(text, { hasAxe }) {
    if (typeof text !== 'string' || !text.trim() || Buffer.byteLength(text, 'utf8') > 16384) {
        throw new Error('Invalid native_checks_markdown.');
    }
    const match = /^# Native checks: (Axe\.Windows|None)\r?\n\r?\n\S[\s\S]*$/.exec(text.trimEnd());
    if (!match) throw new Error('Invalid native-check selection format.');
    if (!hasAxe && match[1] === 'Axe.Windows') {
        throw new Error('Cannot select Axe.Windows without downloaded CI evidence.');
    }
    if (hasAxe && match[1] !== 'Axe.Windows') {
        throw new Error('Must select Axe.Windows when exact-head CI Axe evidence is present.');
    }
    return match[1];
}

function validateSummaryAndFindings(findingsJson, summaryMarkdown, {
    hasAxe, ciRunId, head, preparedSignals = [], preparedRuntimeChecks = [],
}) {
    if (typeof findingsJson !== 'string' || !findingsJson.trim() || Buffer.byteLength(findingsJson, 'utf8') > 1048576) {
        throw new Error('Invalid findings_json.');
    }
    if (typeof summaryMarkdown !== 'string' || !summaryMarkdown.trim() || Buffer.byteLength(summaryMarkdown, 'utf8') > 32768) {
        throw new Error('Invalid summary_markdown.');
    }
    const report = JSON.parse(findingsJson);
    const required = ['version', 'source_sha', 'runtime_checks', 'findings', 'patch_files'];
    if (!report || typeof report !== 'object' || !required.every(k => k in report)) {
        throw new Error('Incomplete structured accessibility output.');
    }
    if (report.version !== 1 || report.source_sha !== head || !Array.isArray(report.runtime_checks)) {
        throw new Error('Accessibility findings JSON version, source_sha, or runtime_checks mismatch.');
    }
    if (!Array.isArray(report.patch_files) || report.patch_files.length !== 0 || !Array.isArray(report.findings) ||
        report.findings.some(f => !f || typeof f !== 'object' || f.disposition === 'fixed' || 'repair_recipe' in f ||
            (f.severity === 'HIGH' && !['remaining', 'blocked'].includes(f.disposition)))) {
        throw new Error('Accessibility review may report valid findings (HIGH must be remaining/blocked), not source repairs.');
    }
    if (preparedRuntimeChecks.length) {
        const byId = new Map(report.runtime_checks.map(c => [c?.id, c]));
        for (const req of preparedRuntimeChecks) {
            const actual = byId.get(req.id);
            if (!actual || actual.status !== req.status || (req.reason && actual.reason !== req.reason)) {
                throw new Error(`Accessibility report omitted or altered required runtime check '${req.id}'.`);
            }
        }
    }
    if (preparedSignals.length) {
        const preparedById = new Map(preparedSignals.map(entry =>
            typeof entry === 'string' ? [entry, { stable_id: entry }] : [entry.stable_id, entry]));
        const reportedIds = new Set();
        for (const f of report.findings) {
            if (!f?.stable_id) continue;
            if (reportedIds.has(f.stable_id)) {
                throw new Error(`Accessibility report contains duplicate finding stable_id '${f.stable_id}'.`);
            }
            const expectedSignal = preparedById.get(f.stable_id);
            if (expectedSignal) {
                if (expectedSignal.severity && f.severity !== expectedSignal.severity) {
                    throw new Error(`Accessibility finding '${f.stable_id}' altered prepared severity '${expectedSignal.severity}'.`);
                }
                if (expectedSignal.file && f.file !== expectedSignal.file) {
                    throw new Error(`Accessibility finding '${f.stable_id}' altered prepared file '${expectedSignal.file}'.`);
                }
                if (Number.isInteger(expectedSignal.line) && f.line !== expectedSignal.line) {
                    throw new Error(`Accessibility finding '${f.stable_id}' altered prepared line ${expectedSignal.line}.`);
                }
            }
            reportedIds.add(f.stable_id);
        }
        const dismissedIds = new Set();
        for (const d of Array.isArray(report.dismissed_signals) ? report.dismissed_signals : []) {
            if (!d || typeof d.stable_id !== 'string' || !d.stable_id.trim()) {
                throw new Error('Accessibility dismissed_signals entry missing stable_id.');
            }
            if (!preparedById.has(d.stable_id)) {
                throw new Error(`Accessibility dismissed_signals references unknown stable_id '${d.stable_id}'.`);
            }
            if (dismissedIds.has(d.stable_id) || reportedIds.has(d.stable_id)) {
                throw new Error(`Accessibility stable_id '${d.stable_id}' is duplicated or both reported and dismissed.`);
            }
            if (typeof d.reason !== 'string' || !d.reason.trim() || typeof d.evidence !== 'string' || !d.evidence.trim()) {
                throw new Error(`Accessibility dismissal for '${d.stable_id}' requires non-empty reason and evidence.`);
            }
            dismissedIds.add(d.stable_id);
        }
        const missing = [...preparedById.keys()].filter(id => !reportedIds.has(id) && !dismissedIds.has(id));
        if (missing.length) {
            throw new Error(`Accessibility report omitted prepared signal(s): ${missing.join(', ')}.`);
        }
    }
    if (hasAxe) {
        if (!/\bAxe(?:\.Windows)?\b/i.test(summaryMarkdown)) {
            throw new Error('Accessibility report must cite CI Axe.Windows evidence when available.');
        }
        if (ciRunId && !summaryMarkdown.includes(String(ciRunId))) {
            throw new Error(`Accessibility report must cite CI run ${ciRunId} when CI Axe evidence is present.`);
        }
    }
    return report;
}

function sourceOutcome(reviewed, mode) {
    if (!reviewed.length) {
        return mode === 'delta'
            ? 'No source findings in this delta. Check prior findings and runtime limits below.'
            : 'No source findings. See runtime coverage limits below.';
    }
    const counts = ['HIGH', 'MEDIUM', 'LOW'].map(level => {
        const count = reviewed.filter(f => f.severity === level).length;
        return count ? `${count} ${level}` : '';
    }).filter(Boolean).join(', ');
    return `Review findings and next steps: ${counts}${mode === 'delta' ? ' in this delta' : ''}.`;
}

export async function publishAccessibilityReview(github, context, core, env = process.env, deps = {}) {
    const verifyCi = deps.verifyCi ?? (async ({ expected, ciRunId, ciRunAttempt, nativeArtifactId }) => {
        const source = {
            id: Number(ciRunId), run_attempt: Number(ciRunAttempt),
            head_sha: expected.head.sha, head_branch: expected.head.ref,
        };
        const trustedSha = env.GITHUB_SHA || context.sha;
        const admitted = await admitSourceReview(github, context, trustedSha, { pull: expected, source });
        if (!admitted) throw new Error('Accessibility requires current exact-head PR CI to publish.');
        if (nativeArtifactId) {
            const verified = verifyCiSecurity({
                environment: {
                    ...env,
                    CI_RUN_ID: String(ciRunId),
                    CI_RUN_ATTEMPT: String(ciRunAttempt),
                    EXPECTED_HEAD_SHA: expected.head.sha,
                    EXPECTED_BASE_SHA: expected.base.sha,
                    HEAD_REF: expected.head.ref,
                    PR_NUMBER: String(expected.number),
                    EXPECTED_WORKFLOW_SHA: trustedSha,
                },
                producerJob: 'native / Native accessibility / Native Axe.Windows smoke',
                artifactNames: (ciRun, producer) => [`ci-accessibility-native-${ciRun.id}-${producer.run_attempt}`],
            });
            if (String(verified.artifacts[0].id) !== String(nativeArtifactId)) {
                throw new Error('Accessibility CI Axe artifact changed before publication.');
            }
        }
    });
    if (env.AGENT_RESULT !== 'success' || env.DETECTION_SUCCESS !== 'true') {
        throw new Error('Accessibility review cannot publish without successful agent and detection.');
    }
    const outputPath = env.GH_AW_AGENT_OUTPUT;
    if (!outputPath) throw new Error('Missing normalized agent output path.');
    const output = JSON.parse(readFileSync(outputPath, 'utf8'));
    if (output.errors?.length || !Array.isArray(output.items) || output.items.length !== 1 ||
        output.items[0]?.type !== 'publish_accessibility_review') {
        throw new Error('Accessibility review did not produce exactly one complete report.');
    }
    const item = output.items[0];
    const admission = JSON.parse(readFileSync(env.ADMISSION_FILE, 'utf8'));
    const { pull: expected, comparisonBase, reviewMode: mode, ciRunId, ciRunAttempt, nativeArtifactId,
        preparedSignals = [], preparedRuntimeChecks = [] } = admission;
    if (!/^[0-9a-f]{40}$/.test(comparisonBase ?? '') || !['full', 'delta'].includes(mode)) {
        throw new Error('Invalid Accessibility admission metadata.');
    }
    const hasAxe = Boolean(nativeArtifactId);
    validateNativeChecks(item.native_checks_markdown, { hasAxe });
    const parsed = validateSummaryAndFindings(item.findings_json, item.summary_markdown, {
        hasAxe, ciRunId, head: expected.head.sha, preparedSignals, preparedRuntimeChecks,
    });
    await verifyCi({ expected, ciRunId, ciRunAttempt, nativeArtifactId });

    const { summary: report, findings } = splitReviewReport(item.summary_markdown.trim());
    if (!report) throw new Error('Empty Accessibility summary.');

    const workflow = 'ghaw-pr-accessibility';
    const repository = context.payload.repository.full_name;
    const prNumber = expected.number;
    const head = expected.head.sha;
    const base = expected.base.sha;
    const target = { ...context.repo, issue_number: prNumber };
    const comments = await github.paginate(github.rest.issues.listComments, { ...target, per_page: 100 });
    const existing = selectReviewComment(comments, workflow, repository);
    const prior = existing?.body?.split(/\r?\n/, 6) ?? [];
    const sameSnapshot = prior[1] === `<!-- reviewed-head: ${head} -->` &&
        prior[2] === `<!-- comparison-base: ${comparisonBase} -->`;
    const priorId = sameSnapshot
        ? /^<!-- accessibility-previous-comment: ([1-9]\d*) -->$/.exec(prior[5])?.[1]
        : existing?.id;

    const url = `${context.serverUrl || 'https://github.com'}/${repository}/actions/runs/${context.runId}`;
    const reviewed = parsed.findings;
    const outcome = sourceOutcome(reviewed, mode);
    const showReport = mode === 'delta' || reviewed.length > 0;
    let body = [
        `<!-- ${workflow} -->`,
        `<!-- reviewed-head: ${head} -->`,
        `<!-- comparison-base: ${comparisonBase} -->`,
        '<!-- review-state: complete -->',
        `<!-- gh-aw-review-run: ${context.runId}:${env.GITHUB_RUN_ATTEMPT || '1'} -->`,
        ...(priorId ? [`<!-- accessibility-previous-comment: ${priorId} -->`] : []),
        '',
        '## Accessibility · Review',
        '',
        `**${outcome}**`,
        '',
        `Coverage: ${mode === 'full' ? 'Full' : 'Delta'} · [workflow run](${url})`,
        '',
        ...(showReport ? [report.replaceAll('@', '&#64;')] : [
            '<details>', '<summary>Evidence and runtime limits</summary>',
            '', report.replaceAll('@', '&#64;'), '', '</details>',
        ]),
    ].join('\n');

    const { data: pr } = await github.rest.pulls.get({ ...context.repo, pull_number: prNumber });
    verifySnapshot(pr, expected, context.payload.repository);

    const eligible = findings.flatMap(candidate => {
        if (candidate.side !== 'RIGHT') return [];
        const matches = reviewed.filter(finding => finding.severity === candidate.severity &&
            ['remaining', 'blocked', 'advice'].includes(finding.disposition) &&
            finding.file === candidate.path && finding.line === candidate.line);
        return matches.length === 1 ? [{ ...candidate, canonicalId: matches[0].stable_id }] : [];
    });
    body = await publishReviewThreads({
        github, core, workflow, body, findings: eligible, env,
        actionable: reviewed.some(f => ['HIGH', 'MEDIUM'].includes(f.severity)),
        target: { ...context.repo, pull_number: prNumber },
        head, base,
    });
    if (body === null) throw new Error('PR changed before Accessibility checkpoint publication.');
    if (priorId) {
        body += `\n\n[Previous Accessibility checkpoint](${context.serverUrl || 'https://github.com'}/${repository}/pull/${prNumber}#issuecomment-${priorId}) (historical review).`;
    }
    if (sameSnapshot) {
        await github.rest.issues.updateComment({ ...context.repo, comment_id: existing.id, body });
    } else {
        await github.rest.issues.createComment({ ...target, body });
    }
}
