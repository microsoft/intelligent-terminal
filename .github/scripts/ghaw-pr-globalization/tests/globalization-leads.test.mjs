import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';
import { readGlobalizationLeads, validGlobalizationLeads } from '../globalization-leads.mjs';

const root = fileURLToPath(new URL('../../../../', import.meta.url));
const rust = 'tools/wta/src/protocol/acp/prompt_context.rs';
const cli = 'src/tools/wtcli/main.cpp';
const rtl = 'src/cascadia/TerminalApp/TabStrip.xaml';
const usage = 'src/cascadia/TerminalApp/AgentUsage.cpp';
const legacy = 'src/renderer/gdi/paint.cpp';
const spawn = 'tools/wta/src/protocol/acp/spawn.rs';

function fixture(t) {
    const cwd = mkdtempSync(join(tmpdir(), 'globalization-leads-'));
    t.after(() => rmSync(cwd, { force: true, recursive: true }));
    const git = (...args) => execFileSync('git', args, { cwd, encoding: 'utf8' }).trim();
    const file = (path, text) => {
        mkdirSync(dirname(join(cwd, path)), { recursive: true });
        writeFileSync(join(cwd, path), text);
    };
    const commit = () => {
        git('add', '-A');
        git('-c', 'user.name=fixture', '-c', 'user.email=fixture@example.test', '-c', 'commit.gpgsign=false',
            '-c', 'core.hooksPath=.', 'commit', '--quiet', '--allow-empty', '-m', 'fixture');
        return git('rev-parse', 'HEAD');
    };
    git('init', '--quiet');
    git('config', 'core.autocrlf', 'false');
    const empty = commit();
    const original = {};
    for (const path of [rust, cli, rtl, usage, legacy, spawn]) {
        original[path] = execFileSync('git', ['show', `HEAD:${path}`], { cwd: root, encoding: 'utf8' });
        file(path, original[path]);
    }
    return { cwd, file, commit, original, empty, base: commit(), scan: (a, b) => readGlobalizationLeads(a, b, cwd) };
}

test('real boundaries stay quiet with complete locale tags, UTF-8, inherited RTL and localized currency', t => {
    const f = fixture(t);
    const result = f.scan(f.empty, f.base);
    assert.deepEqual(result.coverage.map(row => row.status), Array(4).fill('scanned'));
    assert.deepEqual(result.candidates, []);
    assert.ok(validGlobalizationLeads(result));
    // Deliberate exceptions present in actual source: POSIX spawn, GDI CP_ACP,
    // and LTR ToolTip shells whose content binds back to the mirrored row.
    assert.match(f.original[legacy], /MultiByteToWideChar\(CP_ACP/);
    assert.match(f.original[spawn], /LC_ALL/);
    assert.match(f.original[rtl], /<ToolTip FlowDirection="LeftToRight">/);
    assert.match(f.original[usage], /localizedFullText = formatter\.FormatDouble\(amount\)/);
});

test('mutations of real boundaries report stable advisory IDs on added trigger lines only', t => {
    const f = fixture(t);
    const cases = [
        [rust, '    rust_i18n::locale().to_string()', '    rust_i18n::locale()[..5].to_string()', 'rust_i18n::locale()[..5]', 'GLOB-FULL-LOCALE-TAG'],
        [cli, '    return SysAllocString(winrt::to_hstring(s).c_str());',
            '    wchar_t wide[256]{};\n    MultiByteToWideChar(\n        CP_ACP, 0, s.c_str(), -1, wide, 256);\n    return SysAllocString(wide);',
            'CP_ACP, 0', 'GLOB-WTCLI-ANSI-BSTR'],
        [rtl, '<Grid x:Name="HistoryRowGrid"', '<Grid x:Name="HistoryRowGrid"\n                      FlowDirection="LeftToRight"',
            '                      FlowDirection="LeftToRight"', 'GLOB-TABSTRIP-LTR-ROW'],
        [usage, 'const auto localizedFullText = formatter.FormatDouble(amount);',
            'const auto localizedFullText = std::format(L"{:.2f}", amount);', 'std::format(L"{:.2f}", amount)', 'GLOB-USAGE-INVARIANT-AMOUNT'],
    ];
    const expected = cases.map(([path, before, after, needle, ruleId]) => {
        assert.ok(f.original[path].includes(before), path);
        const text = f.original[path].replace(before, after);
        const inserted = text.indexOf(needle, text.indexOf(after));
        assert.ok(inserted >= 0);
        f.file(path, text);
        return { ruleId, path, line: text.slice(0, inserted).split('\n').length };
    });
    const mutated = f.commit();
    const result = f.scan(f.base, mutated);
    assert.deepEqual(result.candidates.map(({ ruleId, path, line }) => ({ ruleId, path, line })), expected);
    assert.ok(validGlobalizationLeads(result));
    f.file(rust, f.original[rust].replace(cases[0][1], cases[0][2]) + '\n// unrelated edit\n');
    const later = f.scan(mutated, f.commit());
    assert.equal(later.coverage[0].status, 'scanned');
    assert.deepEqual(later.candidates, []);
});

test('unrelated constructs, inline examples, deletions and missing boundaries do not become leads', t => {
    const f = fixture(t);
    f.file(rust, f.original[rust].replace('    rust_i18n::locale().to_string()',
        '    // Example only: rust_i18n::locale()[..5]\n    let _example = "locale.truncate(5)";\n    rust_i18n::locale().to_string()') +
        '\n// Outside the locale boundary: tag.truncate(5);\n');
    rmSync(join(f.cwd, cli));
    f.file(usage, f.original[usage].replace('bool isDecimalText(const std::string_view text)',
        '// Invariant protocol parsing does not imply a display formatter.\n    bool isDecimalText(const std::string_view text)'));
    // Rename both row anchors to verify the uncovered boundary is explicit.
    f.file(rtl, f.original[rtl].replace('x:Name="HistoryRowGrid"', 'x:Name="RenamedRow"')
        .replace('x:Name="TabHeaderGrid"', 'x:Name="RenamedHeader"'));
    const result = f.scan(f.base, f.commit());
    assert.deepEqual(result.coverage.map(row => row.status),
        ['scanned', 'skipped-no-added-lines', 'skipped-boundary-not-found', 'scanned']);
    assert.deepEqual(result.candidates, []);
    assert.ok(validGlobalizationLeads(result));
});

test('wrapped Rust truncation points to the added operation or changed argument', t => {
    const f = fixture(t);
    const wrapped = f.original[rust].replace('    rust_i18n::locale().to_string()',
        '    rust_i18n::locale()\n        .chars()\n        .take(\n            5,\n        )\n        .collect()');
    // Rust allows a trailing comma in calls; the line after the call may be
    // the only diff evidence that its limit has changed.
    f.file(rust, wrapped);
    const first = f.commit();
    const lineOf = needle => wrapped.slice(0, wrapped.indexOf(needle, wrapped.indexOf('fn user_locale_tag()'))).split('\n').length;
    assert.deepEqual(f.scan(f.base, first).candidates.map(row => row.line), [lineOf('.take(')]);
    f.file(rust, wrapped.replace('            5,\n', '            2,\n'));
    assert.deepEqual(f.scan(first, f.commit()).candidates.map(row => row.line), [lineOf('            5,')]);
});
