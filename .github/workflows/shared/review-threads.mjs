// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { createHash } from 'node:crypto';

const MAX_THREADS = 5;
const ID = /^[a-z0-9][a-z0-9-]{0,95}$/;
const SHA = /^[a-f0-9]{40}$/;
const BOT = 'github-actions[bot]';

// This is a structured transport, not a parser for the human report.
export function splitReviewReport(report) {
  const appendix = /\r?\n```gh-aw-review-threads\r?\n([\s\S]*?)\r?\n```[ \t]*(?=\r?\n|$)/.exec(report);
  if (!appendix) return { summary: report, findings: [] };
  const tail = report.slice(appendix.index + appendix[0].length);
  const summary = report.slice(0, appendix.index) + tail;
  if (!summary.trim()) return { summary: report, findings: [] };
  try {
    const findings = tail.trim() ? [] : JSON.parse(appendix[1]);
    // Don't let report metadata set the trusted canonical identity.
    return { summary, findings: Array.isArray(findings) ? findings.filter(Boolean)
      .map(({ id, severity, path, side, line, message }) => ({ id, severity, path, side, line, message })) : [] };
  } catch {
    return { summary, findings: [] };
  }
}

function isChangedLine(patch, side, line) {
  if (!patch) return false;
  let left, right;
  for (const row of patch.split('\n')) {
    const hunk = /^@@ -(\d+)(?:,\d+)? \+(\d+)(?:,\d+)? @@/.exec(row);
    if (hunk) {
      left = Number(hunk[1]);
      right = Number(hunk[2]);
    } else if (row.startsWith('-')) {
      if (left++ === line && side === 'LEFT') return true;
    } else if (row.startsWith('+')) {
      if (right++ === line && side === 'RIGHT') return true;
    } else if (row.startsWith(' ')) {
      left++;
      right++;
    }
  }
  return false;
}

const plain = text => text.trim().replace(/\s+/g, ' ')
  .replaceAll('@', '@\u200b').replace(/[\\`*_[\]<>~|&]/g, '\\$&');

// Call only after the trusted publisher has delivered its normal summary.
export async function publishReviewThreads({ github, core, target, workflow, head, base, findings }) {
  const candidates = findings.filter(f => f && ['HIGH', 'MEDIUM'].includes(f.severity) &&
    typeof f.id === 'string' && ID.test(f.id) && typeof f.path === 'string' &&
    ['LEFT', 'RIGHT'].includes(f.side) && Number.isSafeInteger(f.line) && f.line > 0 &&
    typeof f.message === 'string' && f.message.trim() && f.message.length <= 1000);
  if (!candidates.length || !SHA.test(head) || !SHA.test(base)) return;

  const { pulls } = github.rest;
  const request = { ...target, request: { timeout: 8000 } };
  const { GITHUB_RUN_ID: run, GITHUB_RUN_ATTEMPT: attempt, GITHUB_SERVER_URL: server } = process.env;
  const workflowRun = /^\d+$/.test(run ?? '') && /^\d+$/.test(attempt ?? '')
    ? `\n\n[Workflow run](${server ?? 'https://github.com'}/${target.owner}/${target.repo}/actions/runs/${run}/attempts/${attempt})` : '';
  try {
    // REST retains the root comment for both open and resolved threads.
    const prior = await github.paginate(pulls.listReviewComments, { ...request, per_page: 100 });
    const seen = new Set(prior.filter(c => c.user?.login === BOT && !c.in_reply_to_id)
      .flatMap(c => (c.body ?? '').split('\n', 2).map(line => line.trim())));
    const files = await github.paginate(pulls.listFiles, { ...request, per_page: 100 });
    const patches = new Map(files.map(file => [file.filename, file.patch]));
    const current = async () => {
      const { data: pr } = await pulls.get(request);
      return pr.state === 'open' && !pr.draft && pr.head.sha === head && pr.base.sha === base;
    };
    let attempts = 0;
    for (const f of candidates.sort((a, b) => a.severity.localeCompare(b.severity))) {
      if (attempts === MAX_THREADS) break;
      const marker = `<!-- gh-aw-review-thread:${workflow}:${f.id} -->`;
      const canonical = typeof f.canonicalId === 'string' && f.canonicalId
        ? `<!-- gh-aw-canonical-finding:${workflow}:${createHash('sha256').update(f.canonicalId).digest('hex')} -->` : '';
      if (seen.has(marker) || (canonical && seen.has(canonical)) ||
          !isChangedLine(patches.get(f.path), f.side, f.line)) continue;
      if (!await current()) return;
      seen.add(marker);
      if (canonical) seen.add(canonical);
      attempts++;
      try {
        await pulls.createReviewComment({
          ...request, commit_id: head, path: f.path, side: f.side, line: f.line,
          body: `${marker}\n${canonical ? `${canonical}\n` : ''}**${f.severity}** · ${plain(f.message)}\n\nPlease reply with the fix or rationale, then resolve this thread.`
            + `\n\n<!-- reviewed-head: ${head}; observed-base: ${base} -->${workflowRun}`
        });
      } catch {
        core.warning('Could not create a gh-aw inline thread; the finding remains in the PR summary.');
      }
    }
  } catch {
    core.warning('Could not verify gh-aw inline publication; findings remain in the PR summary.');
  }
}
