#!/usr/bin/env node

import fs from 'node:fs';
import path from 'node:path';
import process from 'node:process';
import { execFileSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';

const SHA = /^[0-9a-f]{40}$/;
const MAX_SUMMARY_BYTES = 48 * 1024;
const SOURCE = /\.(c|cc|cpp|cxx|h|hh|hpp|hlsl|idl|ixx|rs|xaml)$/i;

function fail(message) {
    throw new Error(message);
}

function safePath(filename) {
    if (typeof filename !== 'string' || !filename || filename.startsWith('/') ||
        /[\\:\x00-\x1f\x7f]/.test(filename) ||
        filename.split('/').some(part => !part || part === '.' || part === '..'))
        fail('source path must be canonical and repository-relative');
}

function identity(value) {
    if (!Number.isInteger(value?.prNumber) || value.prNumber < 1 ||
        !SHA.test(value.baseSha ?? '') || !SHA.test(value.headSha ?? ''))
        fail('review identity requires a positive PR number and immutable SHAs');
}

function git(args) {
    return execFileSync('git', ['--no-pager', '-c', 'core.fsmonitor=false',
        '-c', `core.hooksPath=${process.platform === 'win32' ? 'NUL' : '/dev/null'}`, ...args], {
        encoding: 'utf8', timeout: 30000, maxBuffer: 16 * 1024 * 1024,
        env: { ...Object.fromEntries(Object.entries(process.env).filter(([key]) => !key.startsWith('GIT_'))),
            GIT_CONFIG_NOSYSTEM: '1', GIT_CONFIG_GLOBAL: process.platform === 'win32' ? 'NUL' : '/dev/null',
            GIT_NO_REPLACE_OBJECTS: '1' },
    });
}

export function classifyPullRequest(files, expected) {
    identity(expected);
    if (!Array.isArray(files) || files.length > 3000) fail('source scope must be a bounded file list');
    const candidates = [];
    const supporting = [];
    for (const file of files) {
        safePath(file.filename);
        const support = /(^|\/)(tests?|ut_[^/]*|ft_[^/]*|LocalTests_[^/]*|UnitTests_[^/]*|WindowsTerminal_UIATests|doc|docs|specs)(\/|$)/i.test(file.filename) ||
            /(^|\/)(tests|test_support|[^/]+_tests)\.rs$/i.test(file.filename);
        const candidate = !support && (file.filename.startsWith('src/') || file.filename.startsWith('tools/wta/')) &&
            (SOURCE.test(file.filename) || /^tools\/wta\/Cargo\.(toml|lock)$/.test(file.filename));
        if (candidate) candidates.push(file);
        else if (support) supporting.push(file);
    }
    return { version: 1, identity: expected, applicable: candidates.length > 0, candidates, supporting };
}

export function prepareScope(expected, directory) {
    identity(expected);
    if (git(['merge-base', expected.baseSha, expected.headSha]).trim() !== expected.baseSha)
        fail('comparison base must be the immutable merge base');
    const files = git(['diff', '--no-ext-diff', '--no-textconv', '--numstat', '--no-renames', '-z',
        expected.baseSha, expected.headSha, '--']).split('\0').filter(Boolean).map(row => {
        const [added, removed, filename, extra] = row.split('\t');
        if (extra !== undefined || !/^(\d+|-)$/.test(added) || !/^(\d+|-)$/.test(removed))
            fail('unexpected source change-size record');
        return { filename, additions: added === '-' ? null : Number(added),
            deletions: removed === '-' ? null : Number(removed) };
    });
    const scope = classifyPullRequest(files, expected);
    fs.mkdirSync(directory, { recursive: true });
    fs.writeFileSync(path.join(directory, 'performance-scope.json'), `${JSON.stringify(scope, null, 2)}\n`);
    fs.writeFileSync(path.join(directory, 'performance-patch.txt'), scope.candidates.length ?
        git(['diff', '--no-ext-diff', '--no-textconv', '--unified=5', expected.baseSha, expected.headSha,
            '--', ...scope.candidates.map(file => `:(literal)${file.filename}`)]) : '');
    return scope;
}

export function verifyPullRequest(pr, expected) {
    identity(expected);
    if (pr?.state !== 'open' || pr.number !== expected.prNumber || pr.head?.sha !== expected.headSha ||
        pr.base?.sha !== expected.expectedBaseSha || pr.base?.repo?.full_name !== expected.repository ||
        pr.head?.repo?.full_name !== expected.headRepository || pr.head?.ref !== expected.headRef ||
        pr.base?.ref !== expected.baseRef || !Number.isInteger(pr.head?.repo?.id) ||
        !Number.isInteger(pr.base?.repo?.id) ||
        (pr.head?.repo?.id === pr.base?.repo?.id) !== (expected.sameRepo === 'true'))
        fail('live PR metadata does not match immutable review inputs');
}

export function validateReviewSummary(summary) {
    if (typeof summary !== 'string' || !summary.trim())
        fail('review summary must contain non-whitespace text');
    if (Buffer.byteLength(summary) > MAX_SUMMARY_BYTES)
        fail('review summary exceeds 48 KiB');
    if (summary.replaceAll('@', '@\u200b').length > MAX_SUMMARY_BYTES)
        fail('review summary after mention escaping exceeds the Conversation budget');
    return summary;
}

export function collectReviewReport(output, directory, head) {
    if (!SHA.test(head ?? '')) fail('report head must be an immutable SHA');
    if (!Array.isArray(output?.items) || output.items.length !== 1 ||
        output.items[0]?.type !== 'submit_performance_report' || output.errors?.length)
        fail('exactly one performance report is required without ingestion errors');
    const markdown = validateReviewSummary(output.items[0].markdown);
    fs.mkdirSync(directory);
    fs.writeFileSync(path.join(directory, '.performance-summary.md'), markdown, { flag: 'wx' });
    fs.writeFileSync(path.join(directory, 'review-head.txt'), `${head}\n`, { flag: 'wx' });
}

export function readReviewSummary(file) {
    const filename = path.resolve(file);
    const directory = path.dirname(filename);
    for (const item of [directory, filename]) {
        if (fs.lstatSync(item).isSymbolicLink() ||
            fs.realpathSync(item).toLowerCase() !== item.toLowerCase())
            fail('review summary path must not contain symlinks or reparse points');
    }
    const stat = fs.lstatSync(filename);
    if (!stat.isFile() || stat.size < 1 || stat.size > MAX_SUMMARY_BYTES)
        fail('review summary must be a regular UTF-8 file within 48 KiB');
    const descriptor = fs.openSync(filename, 'r');
    let contents;
    try {
        const opened = fs.fstatSync(descriptor);
        if (!opened.isFile() || opened.ino !== stat.ino || opened.dev !== stat.dev)
            fail('review summary changed during collection');
        const buffer = Buffer.alloc(MAX_SUMMARY_BYTES + 1);
        let length = 0;
        while (length < buffer.length) {
            const count = fs.readSync(descriptor, buffer, length, buffer.length - length, null);
            if (!count) break;
            length += count;
        }
        if (!length || length > MAX_SUMMARY_BYTES) fail('review summary exceeds 48 KiB');
        const current = fs.lstatSync(filename);
        if (current.isSymbolicLink() || current.ino !== opened.ino || current.dev !== opened.dev)
            fail('review summary changed during collection');
        contents = buffer.subarray(0, length);
    } finally { fs.closeSync(descriptor); }
    return validateReviewSummary(new TextDecoder('utf-8', { fatal: true, ignoreBOM: true }).decode(contents));
}

function option(args, name) {
    const index = args.indexOf(name);
    if (index < 0 || index + 1 >= args.length) fail(`missing ${name}`);
    return args[index + 1];
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
    try {
        const [command, ...args] = process.argv.slice(2);
        if (command === 'collect-report') {
            const { GH_AW_AGENT_OUTPUT, RUNNER_TEMP, HEAD_SHA } = process.env;
            collectReviewReport(JSON.parse(fs.readFileSync(GH_AW_AGENT_OUTPUT, 'utf8')),
                path.join(RUNNER_TEMP, 'performance-summary'), HEAD_SHA);
            process.exit(0);
        }
        const expected = { prNumber: Number(option(args, '--pr')), baseSha: option(args, '--base'),
            headSha: option(args, '--head') };
        if (command === 'prepare') prepareScope(expected, option(args, '--output-dir'));
        else if (command === 'verify-pr') verifyPullRequest(JSON.parse(fs.readFileSync(option(args, '--input'), 'utf8')), {
            ...expected, expectedBaseSha: option(args, '--expected-base'), repository: option(args, '--repo'),
            headRepository: option(args, '--head-repo'), headRef: option(args, '--head-ref'),
            baseRef: option(args, '--base-ref'), sameRepo: option(args, '--same-repo'),
        });
        else fail('usage: performance-review.mjs prepare|verify-pr|collect-report');
    } catch (error) {
        console.error(`performance-review: ${error.message}`);
        process.exitCode = 1;
    }
}
