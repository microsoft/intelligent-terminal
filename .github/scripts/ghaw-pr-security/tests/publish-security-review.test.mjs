import assert from 'node:assert/strict';
import { mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import test from 'node:test';
import { publishSecurityReview } from '../publish-security-review.mjs';
import { createReportTemplate } from '../security-review.mjs';

function makeFixture(t) {
    const dir = mkdtempSync(join(tmpdir(), 'sec-pub-'));
    t.after(() => rmSync(dir, { recursive: true, force: true }));
    const head = 'a'.repeat(40);
    const base = 'b'.repeat(40);
    const repoObj = { id: 1, full_name: 'microsoft/intelligent-terminal' };
    const pr = {
        number: 88, state: 'open', draft: false,
        head: { sha: head, ref: 'feature', repo: repoObj },
        base: { sha: base, ref: 'main', repo: repoObj },
    };
    const scope = {
        version: 1, prNumber: 88, mode: 'guide', repositoryRelation: 'same-repo',
        applicable: true, baseSha: base, observedBaseSha: base, headSha: head,
        scopeSha256: 'c'.repeat(64),
        changedFiles: [{ status: 'M', path: '.github/workflows/report-fixture.yml' }],
    };
    const admissionFile = join(dir, 'admission.json');
    writeFileSync(admissionFile, JSON.stringify({
        pull: pr, comparisonBase: base, scope, ciRunId: '500', ciRunAttempt: '1',
    }));
    const outputFile = join(dir, 'agent_output.json');
    const comments = [], checks = [];
    const github = {
        paginate: async () => [],
        rest: {
            issues: {
                listComments: 'listComments',
                createComment: async arg => { comments.push(arg); },
                updateComment: async arg => { comments.push(arg); },
            },
            pulls: { get: async () => ({ data: pr }) },
            checks: { create: async arg => { checks.push(arg); } },
        },
    };
    const context = {
        repo: { owner: 'microsoft', repo: 'intelligent-terminal' },
        runId: 600,
        serverUrl: 'https://github.com',
        payload: { repository: repoObj },
    };
    const core = { warning() {}, summary: { addRaw() { return this; }, async write() {} } };
    const env = {
        AGENT_RESULT: 'success',
        DETECTION_SUCCESS: 'true',
        GH_AW_AGENT_OUTPUT: outputFile,
        ADMISSION_FILE: admissionFile,
        GITHUB_RUN_ID: '600',
        GITHUB_RUN_ATTEMPT: '1',
        GITHUB_SHA: 'd'.repeat(40),
    };
    const report = { ...createReportTemplate(scope), summary: 'No source findings.' };
    const summaryMd = 'No source findings. Native warning review complete.';
    return { outputFile, comments, checks, github, context, core, env, scope, head, base, report, summaryMd };
}

test('publishSecurityReview accepts complete priority warning dispositions and rejects omitted/unknown IDs without writes', async t => {
    const f = makeFixture(t);
    const verifiedCi = {
        identity: { runId: '500' },
        artifacts: [{ language: 'cpp', name: 'ci-security-cpp-500-1' }],
    };
    const activeWarning = { id: 'CISEC-0123456789ABCDEF', priority: 'high', suppressed: false };
    const loadCiFindings = () => ({ findings: [activeWarning, { id: 'CISEC-1111111111111111', priority: 'low', suppressed: false }] });

    // 1. Omitting active priority warning ID must reject with zero writes.
    writeFileSync(f.outputFile, JSON.stringify({
        errors: [],
        items: [{
            type: 'publish_security_review',
            report_json: JSON.stringify(f.report),
            summary_markdown: f.summaryMd,
            warning_dispositions_json: JSON.stringify({
                version: 1, ci: { runId: '500', runAttempt: 1, headSha: f.head }, findings: [],
            }),
        }],
    }));
    await assert.rejects(
        () => publishSecurityReview(f.github, f.context, f.core, f.env, { verifyCi: () => verifiedCi, loadCiFindings }),
        /missing=1, unknown=0/,
    );
    assert.equal(f.comments.length, 0);
    assert.equal(f.checks.length, 0);

    // 2. Submitting an unknown warning ID must reject with zero writes.
    writeFileSync(f.outputFile, JSON.stringify({
        errors: [],
        items: [{
            type: 'publish_security_review',
            report_json: JSON.stringify(f.report),
            summary_markdown: f.summaryMd,
            warning_dispositions_json: JSON.stringify({
                version: 1, ci: { runId: '500', runAttempt: 1, headSha: f.head },
                findings: [
                    { id: 'CISEC-0123456789ABCDEF', decision: 'ignore', relatedToPr: 'unrelated', reason: 'Existing code', proposal: 'Keep baseline' },
                    { id: 'CISEC-FEDCBA9876543210', decision: 'ignore', relatedToPr: 'unrelated', reason: 'Bogus', proposal: 'None' },
                ],
            }),
        }],
    }));
    await assert.rejects(
        () => publishSecurityReview(f.github, f.context, f.core, f.env, { verifyCi: () => verifiedCi, loadCiFindings }),
        /missing=0, unknown=1/,
    );
    assert.equal(f.comments.length, 0);
    assert.equal(f.checks.length, 0);

    // 3. Exact matching priority warning ID publishes checkpoint comment and check run.
    writeFileSync(f.outputFile, JSON.stringify({
        errors: [],
        items: [{
            type: 'publish_security_review',
            report_json: JSON.stringify(f.report),
            summary_markdown: f.summaryMd,
            warning_dispositions_json: JSON.stringify({
                version: 1, ci: { runId: '500', runAttempt: 1, headSha: f.head },
                findings: [
                    { id: 'CISEC-0123456789ABCDEF', decision: 'ignore', relatedToPr: 'unrelated', reason: 'Existing code', proposal: 'Keep baseline' },
                ],
            }),
        }],
    }));
    await publishSecurityReview(f.github, f.context, f.core, f.env, { verifyCi: () => verifiedCi, loadCiFindings });
    assert.equal(f.comments.length, 1);
    assert.match(f.comments[0].body, /<!-- ghaw-pr-security -->/);
    assert.equal(f.checks.length, 1);
    assert.equal(f.checks[0].conclusion, 'success');
});