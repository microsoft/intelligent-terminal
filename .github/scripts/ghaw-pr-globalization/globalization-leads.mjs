import { execFileSync } from 'node:child_process';

// Small, deliberately asymmetric catalog: a path alone is never a lead.
// Match only the named boundaries, not all slicing, code pages or formatting.
const rules = [
    {
        id: 'GLOB-FULL-LOCALE-TAG',
        path: 'tools/wta/src/protocol/acp/prompt_context.rs',
        boundary: /^fn user_locale_tag\(\) -> String \{[\s\S]*?^}/m,
        construct: /^[ \t]*(?:let[ \t]+(?:mut[ \t]+)?\w+[ \t]*=[ \t]*|return[ \t]+)?&?(?:rust_i18n::locale\(\)|locale(?:_tag)?|tag)\s*(?:\[\s*(?:0\s*)?\.\.=?\s*\d+\s*\]|\.get\(\s*(?:0\s*)?\.\.=?\s*\d+\s*,?\s*\)|\.chars\(\)\s*\.take\(\s*\d+\s*,?\s*\)|\.truncate\(\s*\d+\s*,?\s*\))/gm,
        anchor: /(?:get|take|truncate)\(|\.\.=?/,
        trigger: 'Fixed prefix slice or character limit',
        reason: 'ACP prompt context should preserve the full user locale tag, including script, region and pseudo-locale suffixes.',
    },
    {
        id: 'GLOB-WTCLI-ANSI-BSTR',
        path: 'src/tools/wtcli/main.cpp',
        boundary: /^static BSTR Bstr\(const std::string& s\)\r?\n\{[\s\S]*?^}/m,
        construct: /\b(?:MultiByteToWideChar|WideCharToMultiByte)\s*\(\s*(?:CP_ACP|CP_OEMCP|CP_THREAD_ACP|1252|GetACP\s*\(\s*\)|GetOEMCP\s*\(\s*\))\s*,/g,
        anchor: /\b(?:CP_ACP|CP_OEMCP|CP_THREAD_ACP|1252|GetACP|GetOEMCP)\b/,
        trigger: 'Legacy code page selected for conversion',
        reason: 'wtcli string options arrive as UTF-8 from the wide CLI parser; their BSTR conversion must preserve Unicode.',
    },
    {
        id: 'GLOB-TABSTRIP-LTR-ROW',
        path: 'src/cascadia/TerminalApp/TabStrip.xaml',
        boundary: /<Grid\b(?=[^<>]*\bx:Name\s*=\s*(?:"(?:HistoryRowGrid|TabHeaderGrid)"|'(?:HistoryRowGrid|TabHeaderGrid)'))[^<>]*>/g,
        construct: /\sFlowDirection\s*=\s*(?:"LeftToRight"|'LeftToRight')/g,
        anchor: /LeftToRight/,
        trigger: 'Explicit LeftToRight on a mirrored TabStrip row',
        reason: 'These rows inherit the window direction through TabStrip and supply it to tooltip content; an override can defeat mirroring.',
    },
    {
        id: 'GLOB-USAGE-INVARIANT-AMOUNT',
        path: 'src/cascadia/TerminalApp/AgentUsage.cpp',
        boundary: /if \(!languageTag\.empty\(\) && item->source == "acp_standard"\)[\s\S]*?\bcatch\s*\(/,
        construct: /\b(?:localizedFullText|localizedText)\s*=\s*std::format\(\s*L"\{:\.\d+f\}"\s*,\s*amount\s*\)/g,
        anchor: /std::format/,
        trigger: 'Invariant fixed-decimal std::format replaces locale-aware amount formatting',
        reason: 'The ACP-standard billing display receives a language tag and formats for the reader, unlike the invariant protocol value or fallback.',
    },
];

const maxLeadsPerRule = 20;
const coverageStatuses = ['scanned', 'partial', 'skipped-unchanged', 'skipped-no-added-lines',
    'skipped-boundary-not-found', 'unavailable'];
const sameRule = (row, rule) => row?.ruleId === rule.id && row.path === rule.path;

export function validGlobalizationLeads(payload) {
    if (payload?.status === 'unavailable') return typeof payload.reason === 'string';
    if (payload?.status !== 'advisory' || !Array.isArray(payload.coverage) ||
        payload.coverage.length !== rules.length || !Array.isArray(payload.candidates) ||
        payload.candidates.length > rules.length * maxLeadsPerRule) return false;
    for (const [i, rule] of rules.entries()) {
        const row = payload.coverage[i];
        if (!sameRule(row, rule) || !coverageStatuses.includes(row.status)) return false;
    }
    const seen = new Set();
    return payload.candidates.every(lead => {
        const i = rules.findIndex(rule => sameRule(lead, rule));
        if (i < 0 || !['scanned', 'partial'].includes(payload.coverage[i].status) ||
            !Number.isSafeInteger(lead.line) || lead.line < 1 ||
            lead.trigger !== rules[i].trigger || lead.reason !== rules[i].reason) return false;
        const key = `${lead.ruleId}:${lead.line}`;
        if (seen.has(key)) return false;
        seen.add(key);
        return true;
    });
}

function addedLines(diff) {
    const lines = new Set();
    let line = 0;
    for (const text of diff.split('\n')) {
        const hunk = /^@@ -\d+(?:,\d+)? \+(\d+)(?:,\d+)? @@/.exec(text);
        if (hunk) line = Number(hunk[1]);
        else if (line && text.startsWith('+')) lines.add(line++);
        else if (line && text.startsWith(' ')) line++;
    }
    return lines;
}

export function readGlobalizationLeads(base, head, cwd = process.cwd()) {
    if (![base, head].every(sha => /^[0-9a-f]{40}$/.test(sha ?? ''))) throw Error('Expected immutable Git endpoints.');
    const git = (...args) => execFileSync('git', args, {
        cwd, encoding: 'utf8', maxBuffer: 2 * 1024 * 1024, timeout: 5000,
    });
    const coverage = [], candidates = [];
    for (const rule of rules) {
        const { id: ruleId, path, boundary, construct, anchor, trigger, reason } = rule;
        const covered = status => coverage.push({ ruleId, path, status });
        try {
            const diff = git('diff', '--no-ext-diff', '--no-textconv', '--no-color', '--no-renames',
                '--no-indent-heuristic', '--unified=0', base, head, '--', path);
            if (!diff) {
                covered('skipped-unchanged');
                continue;
            }
            if (/^(?:Binary files |GIT binary patch|(?:new|old|new file) mode (?:120000|160000))/m.test(diff)) {
                covered('unavailable');
                continue;
            }
            const added = addedLines(diff);
            if (!added.size) {
                covered('skipped-no-added-lines');
                continue;
            }
            // Read only immutable blobs. Mask comments while retaining offsets.
            const source = git('show', `${head}:${path}`).replace(
                path.endsWith('.xaml') ? /<!--[\s\S]*?-->/g : /\/\*[\s\S]*?\*\//g,
                comment => comment.replace(/[^\r\n]/g, ' '));
            const regions = [...source.matchAll(new RegExp(boundary.source, boundary.flags.replace('g', '') + 'g'))];
            if (!regions.length) {
                covered('skipped-boundary-not-found');
                continue;
            }
            const hits = new Set();
            for (const region of regions) {
                for (const match of region[0].matchAll(construct)) {
                    const start = region.index + match.index;
                    const offset = start + (anchor ? match[0].search(anchor) : 0);
                    const line = source.slice(0, offset).split('\n').length;
                    if (source.slice(source.lastIndexOf('\n', offset - 1) + 1, offset).includes('//')) continue;
                    if (added.has(line)) {
                        hits.add(line);
                    } else {
                        // The operation may wrap across lines, with only its
                        // argument or call name changed in the comparison.
                        const first = source.slice(0, start).split('\n').length;
                        const changed = match[0].split('\n').findIndex((part, i) => part.trim() && added.has(first + i));
                        if (changed >= 0) hits.add(first + changed);
                    }
                }
            }
            covered(hits.size > maxLeadsPerRule ? 'partial' : 'scanned');
            for (const line of [...hits].slice(0, maxLeadsPerRule))
                candidates.push({ ruleId, path, line, trigger, reason });
        } catch {
            covered('unavailable');
        }
    }
    return { status: 'advisory', coverage, candidates };
}
