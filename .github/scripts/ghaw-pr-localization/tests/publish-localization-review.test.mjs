import assert from 'node:assert/strict';
import { mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import test from 'node:test';
import { publishLocalizationReview } from '../publish-localization-review.mjs';

test('publishLocalizationReview publishes checkpoint comment and rejects missing output', async t => {
    const dir = mkdtempSync(join(tmpdir(), 'l10n-pub-'));
    t.after(() => rmSync(dir, { recursive: true, force: true }));
    const head = 'a'.repeat(40);
    const base = 'b'.repeat(40);
    const repoObj = { id: 1, full_name: 'microsoft/intelligent-terminal' };
    const pr = {
        number: 77, state: 'open', draft: false,
        head: { sha: head, ref: 'feature', repo: repoObj },
        base: { sha: base, ref: 'main', repo: repoObj },
    };
    const admissionFile = join(dir, 'admission.json');
    writeFileSync(admissionFile, JSON.stringify({
        pull: pr, comparisonBase: base, reviewMode: 'full', reviewBaseSha: base,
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
        runId: 400,
        serverUrl: 'https://github.com',
        payload: { repository: repoObj },
    };
    const core = { warning() {}, summary: { addRaw() { return this; }, async write() {} } };
    const env = {
        AGENT_RESULT: 'success',
        DETECTION_SUCCESS: 'true',
        GH_AW_AGENT_OUTPUT: outputFile,
        ADMISSION_FILE: admissionFile,
        GITHUB_RUN_ID: '400',
        GITHUB_RUN_ATTEMPT: '1',
    };

    writeFileSync(outputFile, JSON.stringify({ errors: [], items: [] }));
    await assert.rejects(() => publishLocalizationReview(github, context, core, env), /exactly one/);

    writeFileSync(outputFile, JSON.stringify({
        errors: [],
        items: [{ type: 'publish_localization_review', markdown: '**No localization findings.**' }],
    }));
    await publishLocalizationReview(github, context, core, env);
    assert.equal(comments.length, 1);
    assert.match(comments[0].body, /<!-- ensure-localization -->/);
    assert.match(comments[0].body, /<!-- review-state: complete -->/);
});
