import assert from 'node:assert/strict';
import { mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import test from 'node:test';
import { publishAccessibilityReview } from '../publish-accessibility-review.mjs';

function makeFixture(t, { nativeArtifactId = '555' } = {}) {
    const dir = mkdtempSync(join(tmpdir(), 'a11y-pub-'));
    t.after(() => rmSync(dir, { recursive: true, force: true }));
    const head = 'a'.repeat(40);
    const base = 'b'.repeat(40);
    const repoObj = { id: 1, full_name: 'microsoft/intelligent-terminal' };
    const pr = {
        number: 1571, state: 'open', draft: false,
        head: { sha: head, ref: 'feature', repo: repoObj },
        base: { sha: base, ref: 'main', repo: repoObj },
    };
    const admissionFile = join(dir, 'admission.json');
    writeFileSync(admissionFile, JSON.stringify({
        pull: pr, comparisonBase: base, reviewMode: 'full', reviewBaseSha: base,
        ciRunId: '987654', ciRunAttempt: '1', nativeArtifactId,
    }));
    const outputFile = join(dir, 'agent_output.json');
    const comments = [];
    const github = {
        paginate: async () => [],
        rest: {
            issues: {
                listComments: 'listComments',
                createComment: async arg => { comments.push(arg); },
                updateComment: async arg => { comments.push(arg); },
            },
            pulls: { get: async () => ({ data: pr }) },
        },
    };
    const context = {
        repo: { owner: 'microsoft', repo: 'intelligent-terminal' },
        runId: 300,
        serverUrl: 'https://github.com',
        payload: { repository: repoObj },
    };
    const core = { warning() {} };
    const env = {
        AGENT_RESULT: 'success',
        DETECTION_SUCCESS: 'true',
        GH_AW_AGENT_OUTPUT: outputFile,
        ADMISSION_FILE: admissionFile,
        GITHUB_RUN_ID: '300',
        GITHUB_RUN_ATTEMPT: '1',
    };
    const findingsJson = JSON.stringify({
        version: 1, source_sha: head, runtime_checks: [], findings: [], patch_files: [],
    });
    return { outputFile, comments, github, context, core, env, findingsJson };
}

test('publishAccessibilityReview enforces CI Axe citation when native Axe evidence is present (#1571)', async t => {
    const f = makeFixture(t, { nativeArtifactId: '555' });
    writeFileSync(f.outputFile, JSON.stringify({
        errors: [],
        items: [{
            type: 'publish_accessibility_review',
            findings_json: f.findingsJson,
            summary_markdown: '## Outcome\nNo findings.',
            native_checks_markdown: '# Native checks: None\n\nSkipped.',
        }],
    }));
    await assert.rejects(() => publishAccessibilityReview(f.github, f.context, f.core, f.env), /Must select Axe\.Windows/);

    writeFileSync(f.outputFile, JSON.stringify({
        errors: [],
        items: [{
            type: 'publish_accessibility_review',
            findings_json: f.findingsJson,
            summary_markdown: '## Outcome\nNo findings without mentioning native evidence.',
            native_checks_markdown: '# Native checks: Axe.Windows\n\nReviewed CI Axe output.',
        }],
    }));
    await assert.rejects(() => publishAccessibilityReview(f.github, f.context, f.core, f.env), /must cite CI Axe\.Windows/);

    writeFileSync(f.outputFile, JSON.stringify({
        errors: [],
        items: [{
            type: 'publish_accessibility_review',
            findings_json: f.findingsJson,
            summary_markdown: '## Outcome\nNo findings. CI Axe.Windows evidence from run 987654 reviewed.',
            native_checks_markdown: '# Native checks: Axe.Windows\n\nReviewed CI run 987654.',
        }],
    }));
    await publishAccessibilityReview(f.github, f.context, f.core, f.env, { verifyCi: async () => {} });
    assert.equal(f.comments.length, 1);
    assert.match(f.comments[0].body, /<!-- ghaw-pr-accessibility -->/);
    assert.match(f.comments[0].body, /Axe\.Windows/);
});

test('publishAccessibilityReview rejects mismatched source_sha and stale CI', async t => {
    const f = makeFixture(t, { nativeArtifactId: '' });
    writeFileSync(f.outputFile, JSON.stringify({
        errors: [],
        items: [{
            type: 'publish_accessibility_review',
            findings_json: JSON.stringify({
                version: 1, source_sha: 'c'.repeat(40), runtime_checks: [], findings: [], patch_files: [],
            }),
            summary_markdown: '## Outcome\nNo findings.',
            native_checks_markdown: '# Native checks: None\n\nNo CI Axe.',
        }],
    }));
    await assert.rejects(
        () => publishAccessibilityReview(f.github, f.context, f.core, f.env, { verifyCi: async () => {} }),
        /source_sha/,
    );
    writeFileSync(f.outputFile, JSON.stringify({
        errors: [],
        items: [{
            type: 'publish_accessibility_review',
            findings_json: f.findingsJson,
            summary_markdown: '## Outcome\nNo findings.',
            native_checks_markdown: '# Native checks: None\n\nNo CI Axe.',
        }],
    }));
    await assert.rejects(
        () => publishAccessibilityReview(f.github, f.context, f.core, f.env, {
            verifyCi: async () => { throw new Error('CI superseded'); },
        }),
        /CI superseded/,
    );
});

test('publishAccessibilityReview rejects Axe.Windows claim when CI Axe evidence is absent', async t => {
    const f = makeFixture(t, { nativeArtifactId: '' });
    writeFileSync(f.outputFile, JSON.stringify({
        errors: [],
        items: [{
            type: 'publish_accessibility_review',
            findings_json: f.findingsJson,
            summary_markdown: '## Outcome\nNo findings.',
            native_checks_markdown: '# Native checks: Axe.Windows\n\nClaimed without artifact.',
        }],
    }));
    await assert.rejects(() => publishAccessibilityReview(f.github, f.context, f.core, f.env), /Cannot select Axe\.Windows/);
});
