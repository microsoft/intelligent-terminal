import { execFileSync } from 'node:child_process';
import { linkSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { tmpdir } from 'node:os';
import { CI_ORIGIN_JOB, validateCiArtifact } from '../../skills/pr-security/scripts/security-review.mjs';

const limit = 1024 * 1024;
const filename = 'source-review-evidence.json';
const localeTest = 'protocol::acp::prompt_context::tests::user_locale_tag_returns_current_locale_verbatim';
const sourceScope = [CI_ORIGIN_JOB, 'Upload source-review scope evidence', 'ci-source-scope'];
const producers = {
    architecture: sourceScope,
    localization: sourceScope,
    globalization: ['native / Rust build and unit tests', 'Upload WTA locale test evidence', 'ci-globalization-locale'],
    globalizationLeads: sourceScope,
};

function downloadReceipt(repository, artifactId) {
    const root = mkdtempSync(join(tmpdir(), 'ci-source-review-'));
    try {
        const zip = join(root, 'receipt.zip');
        writeFileSync(zip, execFileSync('gh', ['api', `repos/${repository}/actions/artifacts/${artifactId}/zip`],
            { maxBuffer: limit, timeout: 30000 }));
        const names = execFileSync('unzip', ['-Z1', zip], { encoding: 'utf8', maxBuffer: limit, timeout: 5000 });
        if (names.trimEnd() !== filename) throw Error('Unexpected artifact contents.');
        return execFileSync('unzip', ['-p', zip, filename], { maxBuffer: limit, timeout: 5000 });
    } finally { rmSync(root, { recursive: true, force: true }); }
}

const count = n => Number.isSafeInteger(n) && n >= 0;
const unavailable = reason => ({ status: 'unavailable', reason });

async function validPayload(domain, payload) {
    if (payload?.status === 'unavailable') return typeof payload.reason === 'string';
    if (domain === 'globalizationLeads') {
        // Other consumers use sparse policy checkouts; they don't need this catalog.
        const { validGlobalizationLeads } = await import('../ghaw-pr-globalization/globalization-leads.mjs');
        return validGlobalizationLeads(payload);
    }
    if (domain === 'architecture') {
        return [payload?.changedFiles, payload?.relevantFiles, payload?.unmappedFiles].every(count) &&
            payload.relevantFiles <= payload.changedFiles && payload.unmappedFiles <= payload.changedFiles &&
            payload.areaTouches && !Array.isArray(payload.areaTouches) && typeof payload.areaTouches === 'object' &&
            Object.values(payload.areaTouches).every(n => count(n) && n <= payload.changedFiles) &&
            Array.isArray(payload.renameTouches) && payload.renameTouches.every(entry =>
                [entry?.oldArea, entry?.newArea].every(area => area === null || typeof area === 'string') &&
                count(entry.files) && entry.files <= payload.changedFiles);
    }
    if (domain === 'localization') {
        if (!['complete', 'partial', 'skipped-no-resources'].includes(payload?.status) ||
            !Array.isArray(payload.families) || !Array.isArray(payload.unsupported)) return false;
        const paths = new Set(), locales = new Set();
        let changedKeys = 0, deletedKeys = 0;
        for (const entry of payload.families) {
            if (![entry?.changedKeys, entry?.deletedKeys, entry?.targets, entry?.changedTargetPaths].every(Array.isArray))
                return false;
            changedKeys += entry.changedKeys.length;
            deletedKeys += entry.deletedKeys.length;
            for (const target of entry.targets) {
                if (typeof target?.path !== 'string' || typeof target.locale !== 'string' ||
                    typeof target.base !== 'boolean' || typeof target.head !== 'boolean' ||
                    !(target.base || target.head)) return false;
                paths.add(target.path);
                locales.add(target.locale);
            }
        }
        return payload.counts?.changedKeys === changedKeys && payload.counts.deletedKeys === deletedKeys &&
            payload.counts.affectedTrackedTargets === paths.size && payload.counts.affectedTrackedLocales === locales.size;
    }
    return payload?.test === localeTest && ['passed', 'not-observed'].includes(payload.status);
}

// Call only after shared source-review admission. An earlier producer retained
// by a rerun is deliberately not evidence for the newly admitted attempt.
export async function collectSourceReviewEvidence(github, repo, { run, pr }, comparisonBase, domain,
    download = downloadReceipt) {
    const identity = { version: 1, repository: `${repo.owner}/${repo.repo}`, prNumber: pr.number,
        headSha: run.head_sha, comparisonBase, runId: String(run.id), runAttempt: run.run_attempt };
    const read = key => readPayload(github, repo, run, identity, key, download);
    if (domain !== 'globalization') return { ...identity, domain, payload: await read(domain) };
    // Independent optional producers: a skipped Rust job must not hide source
    // leads, and a missing scope receipt must not invalidate an observed unit.
    const [payload, leads] = await Promise.all([read(domain), read('globalizationLeads')]);
    return { ...identity, domain, payload, leads };
}

async function readPayload(github, repo, run, identity, domain, download) {
    const [jobName, uploadStep, prefix] = producers[domain];
    try {
        const jobs = await github.paginate(github.rest.actions.listJobsForWorkflowRunAttempt,
            { ...repo, run_id: run.id, attempt_number: run.run_attempt, per_page: 100 });
        const current = jobs.filter(job => job.name === jobName);
        const producer = current[0];
        if (current.length !== 1 || producer.run_id !== run.id || producer.run_attempt !== run.run_attempt ||
            producer.head_sha !== run.head_sha || producer.status !== 'completed' || producer.conclusion !== 'success' ||
            producer.steps?.filter(step => step.name === uploadStep &&
                step.status === 'completed' && step.conclusion === 'success').length !== 1)
            return unavailable('No successful evidence producer for the admitted CI attempt.');
        const artifacts = await github.paginate(github.rest.actions.listWorkflowRunArtifacts,
            { ...repo, run_id: run.id, per_page: 100 });
        const artifact = validateCiArtifact(artifacts, run, `${prefix}-${run.id}-${run.run_attempt}`);
        if (!count(artifact.size_in_bytes) || artifact.size_in_bytes > limit) throw Error('Oversized evidence.');
        const bytes = await download(identity.repository, artifact.id);
        if (Buffer.byteLength(bytes) > limit) throw Error('Oversized evidence.');
        const receipt = JSON.parse(bytes);
        if (Object.entries(identity).some(([name, value]) => receipt?.[name] !== value) ||
            !await validPayload(domain, receipt?.data?.[domain])) throw Error('Evidence identity or shape mismatch.');
        return receipt.data[domain];
    } catch {
        return unavailable('Missing, stale or invalid exact-head CI evidence.');
    }
}

export async function stageSourceReviewEvidence(github, repo, admission, comparisonBase, domain, destination) {
    const evidence = await collectSourceReviewEvidence(github, repo, admission, comparisonBase, domain);
    const pending = `${destination}.pending`;
    let written = false;
    try {
        mkdirSync(dirname(destination), { recursive: true });
        writeFileSync(pending, JSON.stringify(evidence), { flag: 'wx' });
        written = true;
        // Publish the full receipt atomically; an I/O failure must not leave
        // a partial file presented to inference as an admitted receipt.
        linkSync(pending, destination);
        return true;
    } catch (error) {
        if (written && error.code === 'EEXIST') throw Error('Unexpected existing source-review evidence path.');
        console.warn(`Optional ${domain} CI evidence could not be staged; review source with a coverage gap.`);
        return false;
    } finally {
        try { if (written) rmSync(pending, { force: true }); } catch { /* The pending path is not a review input. */ }
    }
}
