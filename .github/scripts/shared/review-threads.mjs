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

// Keep checkpoint metadata and the cumulative report intact for
// incremental admission. Native reviews, not the checkpoint, own the UI.
function checkpoint(body, url) {
  const lines = body.split('\n');
  const end = /^<!-- (?:ghaw-pr-performance-run|gh-aw-review-run):/.test(lines[4]) ? 5 : 4;
  const linked = `${lines.slice(0, end).join('\n')}\n\n[Open the native GitHub review](${url})\n\n` +
    `<details>\n<summary>Cumulative review checkpoint</summary>\n\n${lines.slice(end).join('\n').trimStart()}\n\n</details>`;
  return linked.length <= 65536 ? linked : body;
}

// Call from an already-admitted publisher, and persist the returned checkpoint
// using its existing issue comment. Never retry a potentially accepted POST.
export async function publishReviewThreads({ github, core, target, workflow, head, base, body, findings,
  actionable = false, env = process.env }) {
  const candidates = (findings ?? []).filter(f => f && ['HIGH', 'MEDIUM'].includes(f.severity) &&
    typeof f.id === 'string' && ID.test(f.id) &&
    typeof f.message === 'string' && f.message.trim() && f.message.length <= 1000);
  if ((!actionable && !candidates.length) || !SHA.test(head) || !SHA.test(base)) return body;

  const { pulls } = github.rest;
  const request = { ...target, request: { timeout: 8000 } };
  const { GITHUB_RUN_ID: run, GITHUB_RUN_ATTEMPT: attempt, GITHUB_SERVER_URL: server } = env;
  if (!/^\d+$/.test(run ?? '') || !/^\d+$/.test(attempt ?? '')) return body;
  const repoUrl = `${server ?? 'https://github.com'}/${target.owner}/${target.repo}`;
  const prUrl = `${repoUrl}/pull/${target.pull_number}`;
  const workflowRun = `\n\n[Workflow run](${repoUrl}/actions/runs/${run}/attempts/${attempt})`;
  // Use the run ID (not the attempt) so a manual rerun cannot resubmit.
  const reviewMarker = `<!-- gh-aw-native-review:${workflow}:${run}:${head}:${base} -->`;
  const reportHash = createHash('sha256').update(JSON.stringify([body, candidates])).digest('hex');
  const reportMarker = `<!-- gh-aw-native-report:${reportHash} -->`;
  const findReview = async () => (await github.paginate(pulls.listReviews, { ...request, per_page: 100 }))
    .find(r => r.user?.login === BOT && r.commit_id === head &&
      r.state === 'COMMENTED' && r.body?.startsWith(`${reviewMarker}\n`));
  const current = async () => {
    const { data: pr } = await pulls.get(request);
    return pr.state === 'open' && !pr.draft && pr.head.sha === head && pr.base.sha === base;
  };
  const root = c => c.user?.login === BOT && !c.in_reply_to_id && Number.isSafeInteger(c.id);
  const roots = comments => new Map(comments.filter(root).flatMap(c =>
    (c.body ?? '').split('\n', 2).map(line => [line.trim(), c])));
  const threadLink = c => `${prUrl}#discussion_r${c.id}`;
  const rows = new Map(), planned = [];
  let review;
  try {
    review = await findReview();
    if (review) {
      if (!await current()) return null;
      // The workflow's rerun can produce different findings on the same SHA.
      // Preserve them in a standalone checkpoint without linking an old report.
      return review.body.split('\n', 2)[1] === reportMarker
        ? checkpoint(body, `${prUrl}#pullrequestreview-${review.id}`) : body;
    }
    // REST retains native root comments for both open and resolved threads.
    let seen = new Map(), patches = new Map();
    if (candidates.length) {
      try {
        seen = roots(await github.paginate(pulls.listReviewComments, { ...request, per_page: 100 }));
        const files = await github.paginate(pulls.listFiles, { ...request, per_page: 100 });
        patches = new Map(files.map(file => [file.filename, file.patch]));
      } catch {
        core.warning('Could not verify gh-aw inline anchors or deduplication; publishing the overview only.');
      }
    }
    const nominations = candidates.map(f => {
      const marker = `<!-- gh-aw-review-thread:${workflow}:${f.id} -->`;
      const canonical = typeof f.canonicalId === 'string' && f.canonicalId
        ? `<!-- gh-aw-canonical-finding:${workflow}:${createHash('sha256').update(f.canonicalId).digest('hex')} -->` : marker;
      const prior = seen.get(marker) ?? seen.get(canonical);
      const { path, side, line } = f;
      const anchored = typeof path === 'string' && ['LEFT', 'RIGHT'].includes(side) &&
        Number.isSafeInteger(line) && line > 0 && isChangedLine(patches.get(path), side, line);
      return { f, marker, canonical, prior, anchored };
    });
    const priority = n => n.prior ? 0 : n.anchored ? 1 : 2;
    const bySeverity = (a, b) => a.f.severity.localeCompare(b.f.severity);
    // Let existing roots win first, then valid anchors, then summary-only
    // nominations. An unanchorable duplicate must not claim a finding's slot.
    nominations.sort((a, b) => priority(a) - priority(b) || bySeverity(a, b));
    const nominated = new Set();
    for (const { f, marker, canonical, prior, anchored } of nominations) {
      if (nominated.has(marker) || nominated.has(canonical)) continue;
      nominated.add(marker).add(canonical);
      rows.set(marker, { f, prior });
      if (prior || !anchored || planned.length >= MAX_THREADS) continue;
      const { path, side, line } = f;
      planned.push({ path, side, line,
        body: `${marker}\n${canonical !== marker ? `${canonical}\n` : ''}**${f.severity}** · ${plain(f.message)}\n\n` +
          'Reply with your disposition: **Fixed** (commit or evidence), **Won’t fix** (rationale), or ' +
          '**Deferred** (owner or issue). Then use GitHub’s **Resolve conversation** when no work remains; ' +
          'leave it open while work is outstanding.' +
          `\n\n<!-- reviewed-head: ${head}; observed-base: ${base} -->${workflowRun}` });
    }
    const overview = associated => `${reviewMarker}\n${reportMarker}\n${body}` + (rows.size ? '\n\n### Finding threads\n\n' +
      [...rows].sort((a, b) => bySeverity(a[1], b[1])).map(([marker, { f, prior }]) => {
        const verified = associated.get(marker);
        const status = verified ? `[Thread in this review](${threadLink(verified)})` :
          prior ? `[Existing thread](${threadLink(prior)})` : 'Summary only (no verified thread)';
        return `- **${f.severity}** · \`${f.id}\`: ${status}`;
      }).join('\n') + '\n\nOpen or resolve conversations on GitHub; these links do not report live status.' : '') +
      workflowRun;
    const initial = overview(new Map());
    // Check after reading the diff and prior reviews, immediately before POST.
    if (!await current()) return null;
    if (initial.length > 65536) return body;
    try {
      ({ data: review } = await pulls.createReview({
        ...request, commit_id: head, event: 'COMMENT', body: initial, comments: planned
      }));
    } catch {
      // A transport failure can mean GitHub accepted the review but lost the
      // response. Read back once; fall back to the checkpoint, never another POST.
      review = await findReview();
      if (!review) throw Error('Native review not verified.');
      if (review.body.split('\n', 2)[1] !== reportMarker) return await current() ? body : null;
    }
    if (review.state !== 'COMMENTED' || review.commit_id !== head || !Number.isSafeInteger(review.id))
      throw Error('Native review response did not match the reviewed snapshot.');
    if (planned.length) {
      try {
        const review_id = review.id;
        const associated = roots((await github.paginate(pulls.listCommentsForReview,
          { ...request, review_id, per_page: 100 })).filter(c => c.pull_request_review_id === review_id));
        const linked = overview(associated);
        if (linked !== initial && linked.length <= 65536)
          await pulls.updateReview({ ...request, review_id, body: linked });
      } catch {
        core.warning('Could not verify native thread links; the review still contains the overview.');
      }
    }
  } catch {
    core.warning('Could not verify the native gh-aw review; findings remain in the PR summary.');
    return await current() ? body : null;
  }
  // Keep the checkpoint from advancing if publication raced a new revision.
  return await current() ? checkpoint(body, `${prUrl}#pullrequestreview-${review.id}`) : null;
}
