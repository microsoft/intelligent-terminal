import { createHash } from 'node:crypto';
import { execFileSync } from 'node:child_process';
import { mkdirSync, mkdtempSync, readFileSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { verifySnapshot } from '../shared/review-snapshot.mjs';
import { selectReviewComment } from '../shared/incremental-review.mjs';
import { splitReviewReport, publishReviewThreads } from '../shared/review-threads.mjs';
import { validateHostedReport } from './hosted-security-report.mjs';
import { validateCiWarningProposals, verifyCiSecurity } from './security-review.mjs';

export function verifyWarningIdCoverage(dispositionsJson, verified, repoFull, env, loadFindings) {
    const parsed = JSON.parse(dispositionsJson);
    const submittedIds = new Set(
        (Array.isArray(parsed?.findings) ? parsed.findings : [])
            .map(entry => entry?.id)
            .filter(id => typeof id === 'string' && id.trim()),
    );
    const expectedIds = new Set();
    const readCiFindings = loadFindings ?? ((artifact, dir) => {
        execFileSync('gh', ['run', 'download', String(verified.identity.runId), '--repo', repoFull,
            '--name', artifact.name, '--dir', dir], { stdio: 'pipe', env, timeout: 30000 });
        return JSON.parse(readFileSync(join(dir, 'findings.json'), 'utf8'));
    });
    const root = mkdtempSync(join(tmpdir(), 'sec-ci-verify-'));
    try {
        for (const artifact of verified.artifacts ?? []) {
            const dir = join(root, artifact.language);
            mkdirSync(dir, { recursive: true });
            const ciFindings = readCiFindings(artifact, dir);
            for (const item of Array.isArray(ciFindings?.findings) ? ciFindings.findings : []) {
                const level = String(item?.priority ?? item?.severity ?? '').toLowerCase();
                if (item && ['high', 'medium'].includes(level) &&
                    item.suppressed !== true && typeof item.id === 'string' && item.id.trim()) {
                    expectedIds.add(item.id);
                }
            }
        }
    } finally {
        rmSync(root, { recursive: true, force: true });
    }
    const missing = [...expectedIds].filter(id => !submittedIds.has(id));
    const unknown = [...submittedIds].filter(id => !expectedIds.has(id));
    if (missing.length || unknown.length) {
        throw new Error(`Security CI warning dispositions mismatch (missing=${missing.length}, unknown=${unknown.length}).`);
    }
}

export async function publishSecurityReview(github, context, core, env = process.env, deps = {}) {
    if (env.AGENT_RESULT !== 'success' || env.DETECTION_SUCCESS !== 'true') {
        throw new Error('Security review cannot publish without successful agent and detection.');
    }
    const outputPath = env.GH_AW_AGENT_OUTPUT;
    if (!outputPath) throw new Error('Missing normalized agent output path.');
    const output = JSON.parse(readFileSync(outputPath, 'utf8'));
    if (output.errors?.length || !Array.isArray(output.items) || output.items.length !== 1 ||
        output.items[0]?.type !== 'publish_security_review') {
        throw new Error('Security review did not produce exactly one complete report.');
    }
    const item = output.items[0];
    const admission = JSON.parse(readFileSync(env.ADMISSION_FILE, 'utf8'));
    const { pull: expected, comparisonBase, scope, ciRunId, ciRunAttempt } = admission;
    if (!/^[0-9a-f]{40}$/.test(comparisonBase ?? '') || !scope) {
        throw new Error('Invalid Security admission metadata.');
    }
    if (typeof item.warning_dispositions_json !== 'string' || !item.warning_dispositions_json.trim()) {
        throw new Error('Security review requires non-empty warning_dispositions_json.');
    }

    const ciEnv = {
        ...env,
        PR_NUMBER: String(expected.number),
        EXPECTED_HEAD_SHA: expected.head.sha,
        EXPECTED_BASE_SHA: expected.base.sha,
        COMPARISON_BASE_SHA: comparisonBase,
        HEAD_REF: expected.head.ref,
        EXPECTED_WORKFLOW_SHA: env.GITHUB_SHA || context.sha,
        CI_RUN_ID: String(ciRunId),
        CI_RUN_ATTEMPT: String(ciRunAttempt),
    };
    const checkCi = deps.verifyCi ?? (() => verifyCiSecurity({ environment: ciEnv, requirePublic: true }));
    const verifiedCi = checkCi();

    const reportInput = JSON.parse(item.report_json);
    if (typeof item.summary_markdown === 'string' && item.summary_markdown.trim()) {
        reportInput.summaryMarkdown = item.summary_markdown;
    }
    // Stamp trusted warning dispositions digest before validating report and warning proposals.
    const dispositionsBytes = item.warning_dispositions_json;
    reportInput.ciWarningDispositionsSha256 = createHash('sha256').update(dispositionsBytes, 'utf8').digest('hex');

    const { report, summary, blocking } = validateHostedReport(reportInput, scope);
    validateCiWarningProposals(dispositionsBytes, report, scope, ciEnv);
    const checkCoverage = deps.verifyWarningCoverage ?? verifyWarningIdCoverage;
    if (verifiedCi?.artifacts) {
        checkCoverage(dispositionsBytes, verifiedCi, context.payload.repository.full_name, ciEnv, deps.loadCiFindings);
    }

    const { summary: cleanSummary, findings: rawNominations } = splitReviewReport(summary);
    if (!cleanSummary.trim()) throw new Error('Security summary is empty.');

    const eligible = rawNominations.flatMap(candidate => {
        if (candidate.side !== 'RIGHT') return [];
        const matches = report.findings.filter(f =>
            f.severity.toUpperCase() === candidate.severity &&
            f.file === candidate.path &&
            Number.isInteger(f.startLine) && Number.isInteger(f.endLine) &&
            candidate.line >= f.startLine && candidate.line <= f.endLine);
        return matches.length === 1 ? [{ ...candidate, canonicalId: matches[0].id }] : [];
    });

    const workflow = 'ghaw-pr-security';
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
        '## Security · Review',
        '',
        cleanSummary.replaceAll('@', '@\u200b'),
        '',
        `Workflow: ${runUrl}`,
    ].join('\n');
    if (body.length > 65536) throw new Error('Security comment exceeds GitHub comment limit.');

    body = await publishReviewThreads({
        github, core, workflow, body, findings: eligible, env,
        actionable: blocking,
        target: { ...context.repo, pull_number: prNumber },
        head, base,
    });
    if (body === null) throw new Error('PR changed before Security checkpoint publication.');

    if (existing) {
        await github.rest.issues.updateComment({ ...context.repo, comment_id: existing.id, body });
    } else {
        await github.rest.issues.createComment({ ...target, body });
    }

    await github.rest.checks.create({
        ...context.repo,
        name: 'Intelligent Terminal security review',
        head_sha: head,
        status: 'completed',
        conclusion: blocking ? 'action_required' : 'success',
        details_url: runUrl,
        external_id: `security-review-${context.runId}-${runAttempt}`,
        output: {
            title: blocking ? 'High-severity security guidance requires review' : 'Security review complete',
            summary: cleanSummary,
        },
    });
    await core.summary.addRaw(cleanSummary).write();
}