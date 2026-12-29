import assert from 'node:assert/strict';
import { mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import test from 'node:test';
import { collectSourceReviewEvidence, stageSourceReviewEvidence } from './source-review-evidence.mjs';

const repo = { owner: 'owner', repo: 'repo' };
const head = 'a'.repeat(40), base = 'b'.repeat(40);
const admitted = { run: { id: 47, run_attempt: 2, head_sha: head }, pr: { number: 31 } };
const architecture = { changedFiles: 2, relevantFiles: 2, unmappedFiles: 1,
    areaTouches: { 'src/cascadia/TerminalCore': 1 }, renameTouches: [] };
const localization = { status: 'complete', unsupported: [],
    families: [{ changedKeys: ['Title'], deletedKeys: ['OldTitle'], changedTargetPaths: [],
        targets: [{ path: 'tools/wta/locales/fr-FR.yml', locale: 'fr-FR', base: true, head: true }] }],
    counts: { changedKeys: 1, deletedKeys: 1, affectedTrackedTargets: 1, affectedTrackedLocales: 1 } };
const globalization = { status: 'passed',
    test: 'protocol::acp::prompt_context::tests::user_locale_tag_returns_current_locale_verbatim' };

function fixture(domain) {
    const rust = domain === 'globalization';
    const completed = { status: 'completed', conclusion: 'success' };
    const f = {
        jobs: [{ name: rust ? 'native / Rust build and unit tests' : 'native / performance-scope',
            run_id: 47, run_attempt: 2, head_sha: head, ...completed,
            steps: [{ name: rust ? 'Upload WTA locale test evidence' : 'Upload source-review scope evidence', ...completed }] }],
        artifacts: [{ name: `${rust ? 'ci-globalization-locale' : 'ci-source-scope'}-47-2`, id: 83,
            expired: false, size_in_bytes: 420, workflow_run: { id: 47, head_sha: head } }],
        receipt: { version: 1, repository: 'owner/repo', prNumber: 31, headSha: head, comparisonBase: base,
            runId: '47', runAttempt: 2, data: structuredClone({ architecture, localization, globalization }) },
    };
    const getJobs = () => {}, getArtifacts = () => {};
    const github = {
        rest: { actions: { listJobsForWorkflowRunAttempt: getJobs, listWorkflowRunArtifacts: getArtifacts } },
        async paginate(method, args) {
            assert.equal(args.run_id, 47);
            if (method === getJobs) {
                assert.equal(args.attempt_number, 2);
                return f.jobs;
            }
            assert.equal(method, getArtifacts);
            return f.artifacts;
        },
    };
    f.downloads = 0;
    f.read = () => collectSourceReviewEvidence(github, repo, admitted, base, domain, (name, id) => {
        assert.equal(name, 'owner/repo');
        f.downloads++;
        assert.ok(id === 83 || (id === 84 && f.scopeReceipt));
        return JSON.stringify(id === 83 ? f.receipt : f.scopeReceipt);
    });
    return f;
}

test('only the requested exact-head domain payload is staged', async () => {
    for (const [domain, expected] of Object.entries({ architecture, localization, globalization })) {
        const f = fixture(domain);
        const { payload, leads, ...identity } = await f.read();
        assert.deepEqual(payload, expected);
        assert.deepEqual(identity, { domain, version: 1, repository: 'owner/repo', prNumber: 31,
            headSha: head, comparisonBase: base, runId: '47', runAttempt: 2 });
        assert.equal(f.downloads, 1);
        assert.equal(leads?.status, domain === 'globalization' ? 'unavailable' : undefined);
    }
});

test('Globalization independently stages source leads and existing Rust evidence for the same attempt', async () => {
    const f = fixture('globalization');
    const scope = fixture('architecture');
    const leads = { status: 'advisory', candidates: [], coverage: [
        { ruleId: 'GLOB-FULL-LOCALE-TAG', path: 'tools/wta/src/protocol/acp/prompt_context.rs', status: 'scanned' },
        { ruleId: 'GLOB-WTCLI-ANSI-BSTR', path: 'src/tools/wtcli/main.cpp', status: 'skipped-unchanged' },
        { ruleId: 'GLOB-TABSTRIP-LTR-ROW', path: 'src/cascadia/TerminalApp/TabStrip.xaml', status: 'skipped-no-added-lines' },
        { ruleId: 'GLOB-USAGE-INVARIANT-AMOUNT', path: 'src/cascadia/TerminalApp/AgentUsage.cpp', status: 'unavailable' },
    ] };
    f.jobs.push(scope.jobs[0]);
    f.artifacts.push({ ...scope.artifacts[0], id: 84 });
    f.scopeReceipt = { ...scope.receipt, data: { globalizationLeads: leads } };
    assert.deepEqual((await f.read()).leads, leads);
    f.jobs[0].conclusion = 'skipped';
    const noRust = await f.read();
    assert.equal(noRust.payload.status, 'unavailable');
    assert.deepEqual(noRust.leads, leads);
    f.jobs[0].conclusion = 'success';
    f.jobs[1].run_attempt = 1;
    assert.equal((await f.read()).leads.status, 'unavailable');
    f.jobs[1].run_attempt = 2;
    f.scopeReceipt.headSha = 'c'.repeat(40);
    assert.equal((await f.read()).leads.status, 'unavailable');
    f.scopeReceipt.headSha = head;
    leads.candidates.push({ ...leads.coverage[1], line: 42 });
    const invalid = await f.read();
    assert.equal(invalid.leads.status, 'unavailable');
    assert.deepEqual(invalid.payload, globalization);
});

test('earlier attempts, skipped uploads, and ambiguous or expired artifacts are unavailable without download', async () => {
    for (const change of [
        f => { f.jobs[0].run_attempt = 1; },
        f => { f.jobs[0].steps[0].conclusion = 'skipped'; },
        f => { f.artifacts[0].expired = true; },
        f => { f.artifacts.push({ ...f.artifacts[0], id: 84 }); },
    ]) {
        const f = fixture('architecture');
        change(f);
        assert.equal((await f.read()).payload.status, 'unavailable');
        assert.equal(f.downloads, 0);
    }
});

test('wrong receipt identity and inconsistent localization counts do not become clean evidence', async () => {
    for (const change of [
        f => { f.receipt.headSha = 'c'.repeat(40); },
        f => { f.receipt.comparisonBase = 'c'.repeat(40); },
        f => { f.receipt.runAttempt = 1; },
        f => { f.receipt.data.localization.counts.deletedKeys = 0; },
    ]) {
        const f = fixture('localization');
        change(f);
        assert.equal((await f.read()).payload.status, 'unavailable');
    }
    const skipped = fixture('globalization');
    skipped.receipt.data.globalization.status = 'not-observed';
    assert.equal((await skipped.read()).payload.status, 'not-observed');
});

test('optional receipt staging failure leaves source processing available', async t => {
    const dir = mkdtempSync(join(tmpdir(), 'ci-source-evidence-test-'));
    t.after(() => rmSync(dir, { recursive: true, force: true }));
    const notDirectory = join(dir, 'ordinary-file');
    writeFileSync(notDirectory, 'fixture');
    const github = { paginate: async () => [], rest: { actions: {} } };
    assert.equal(await stageSourceReviewEvidence(github, repo, admitted, base, 'architecture',
        join(notDirectory, 'ci-scope.json')), false);
    const receipt = join(dir, 'ci-scope.json');
    assert.equal(await stageSourceReviewEvidence(github, repo, admitted, base, 'architecture', receipt), true);
    await assert.rejects(stageSourceReviewEvidence(github, repo, admitted, base, 'architecture', receipt),
        /Unexpected existing source-review evidence path/);
});
