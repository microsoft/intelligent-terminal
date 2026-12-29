import { execFileSync } from 'node:child_process';
import { verifySnapshot } from '../shared/review-snapshot.mjs';

export { verifySnapshot };
// Product code, declarative dependencies and workflow/agent ownership can
// change design even in a one-line patch. General prose is not that signal.
export const architectureReviewPath = file =>
    /^(?:src|tools|build|installer)\/.+\.(?:cpp|h|hpp|inl|rs|idl|cs|xaml|ps1|py|mjs|json|toml|lock|props|targets|vcxproj|slnx?)$/.test(file) ||
    /^(?:AGENTS\.md|ARCHITECTURE\.md|Directory\.Build\.(?:props|targets)|OpenConsole\.slnx|vcpkg\.json|doc\/ORGANIZATION\.md)$/.test(file) ||
    /^(?:doc\/specs\/|\.github\/(?:(?:agents|skills|workflows)\/|scripts\/(?:ghaw-pr-[^/]+|shared)\/))/.test(file) && !excluded(file);

function excluded(filename) {
    return /^(dep|oss|vendor|node_modules|Generated Files)\//.test(filename) ||
        /(^|\/)(Cargo\.lock|package-lock\.json|npm-shrinkwrap\.json|yarn\.lock|pnpm-lock\.yaml|packages\.lock\.json)$/.test(filename) ||
        /^\.github\/workflows\/[^/]+\.lock\.yml$/.test(filename);
}

// Named components in doc/ORGANIZATION.md, .github/copilot-instructions.md
// and AGENTS.md. This is path-based routing, not a dependency graph.
const areas = [
    'src/cascadia/TerminalConnection', 'src/cascadia/TerminalCore', 'src/cascadia/TerminalControl',
    'src/cascadia/TerminalApp', 'src/cascadia/TerminalSettingsModel', 'src/cascadia/TerminalSettingsEditor',
    'src/cascadia/WindowsTerminal', 'src/cascadia/CascadiaPackage', 'src/cascadia/WpfTerminalControl',
    'src/host', 'src/renderer', 'src/terminal/parser', 'src/terminal/adapter', 'src/buffer', 'tools/wta',
];

export function countAreaTouches(nameStatus) {
    const fields = nameStatus.split('\0');
    if (fields.pop() !== '') throw Error('Incomplete architecture change list.');
    const mapped = new Map(), renames = new Map(), seen = new Set();
    let unmappedFiles = 0, relevantFiles = 0;
    const area = file => areas.find(prefix => file.startsWith(`${prefix}/`)) ?? null;
    const canonical = file => file && !/[\\\x00-\x1f\x7f]/.test(file) &&
        file.split('/').every(part => part && part !== '.' && part !== '..');
    for (let i = 0; i < fields.length;) {
        const status = fields[i++];
        const renamed = /^R\d{1,3}$/.test(status);
        const old = renamed ? fields[i++] : null;
        const file = fields[i++];
        if ((!renamed && !/^[ADMT]$/.test(status)) || !canonical(file) ||
            (renamed && (!canonical(old) || old === file)) || seen.has(file))
            throw Error('Invalid or duplicate architecture change record.');
        seen.add(file);
        if (!excluded(file) || (old && !excluded(old))) relevantFiles++;
        const newArea = area(file);
        const touches = new Set([newArea]);
        if (renamed) {
            const oldArea = area(old);
            touches.add(oldArea);
            const key = JSON.stringify([oldArea, newArea]);
            renames.set(key, (renames.get(key) ?? 0) + 1);
        }
        if (touches.delete(null)) unmappedFiles++;
        for (const name of touches) mapped.set(name, (mapped.get(name) ?? 0) + 1);
    }
    return {
        changedFiles: seen.size, relevantFiles, unmappedFiles,
        areaTouches: Object.fromEntries([...mapped].sort()),
        renameTouches: [...renames.keys()].sort().map(key => {
            const [oldArea, newArea] = JSON.parse(key);
            return { oldArea, newArea, files: renames.get(key) };
        }),
    };
}

export function readAreaTouches(base, head) {
    if (![base, head].every(sha => /^[0-9a-f]{40}$/.test(sha ?? ''))) throw Error('Invalid architecture comparison.');
    return countAreaTouches(execFileSync('git', ['--no-pager', 'diff', '--no-ext-diff', '--no-textconv',
        '--find-renames=50%', '--name-status', '-z', base, head, '--'],
    { encoding: 'utf8', maxBuffer: 2 * 1024 * 1024 }));
}

export function classifyChanges(files) {
    let relevantLines = 0;
    let relevantFiles = 0;
    const seen = new Set();
    for (const file of files) {
        if (typeof file.filename !== 'string' || seen.has(file.filename) ||
            ![file.additions, file.deletions].every(value => Number.isSafeInteger(value) && value >= 0))
            throw Error('Invalid or duplicate changed-file metadata.');
        seen.add(file.filename);
        if (excluded(file.filename) && (!file.previous_filename || excluded(file.previous_filename))) continue;
        relevantFiles++;
        relevantLines += file.additions + file.deletions;
        if (!Number.isSafeInteger(relevantLines)) throw Error('Change-size count overflow.');
    }
    return { relevantLines, relevantFiles };
}

export async function prepareReview(github, context) {
    const expected = context.payload.pull_request;
    const repository = context.payload.repository;
    const request = { ...context.repo, pull_number: expected.number };
    const readPr = async () => (await github.rest.pulls.get(request)).data;
    verifySnapshot(expected, expected, repository);
    const pr = await readPr();
    verifySnapshot(pr, expected, repository);
    // GitHub returns at most 3,000 PR files; never treat a partial list as complete.
    if (!Number.isSafeInteger(pr.changed_files) || pr.changed_files < 0 || pr.changed_files > 3000)
        throw Error('Complete PR file metadata is unavailable (GitHub limit: 3,000 files).');
    const files = await github.paginate(github.rest.pulls.listFiles, { ...request, per_page: 100 });
    if (files.length !== pr.changed_files) throw Error('Incomplete or changing PR file list.');
    const { data: comparison } = await github.rest.repos.compareCommits({
        ...context.repo, base: expected.base.sha, head: expected.head.sha, per_page: 1 });
    const comparisonBase = comparison.merge_base_commit?.sha;
    if (!/^[0-9a-f]{40}$/.test(comparisonBase ?? '')) throw Error('Missing comparison merge base.');
    verifySnapshot(await readPr(), expected, repository);
    return { comparisonBase, ...classifyChanges(files) };
}
