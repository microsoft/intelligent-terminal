# Copilot PR Review Loop — Workflow

PR Delivery starts gh-aw intake for Intelligent Terminal and supplies the
target PR, trusted snapshot, authorized edit and validation scope, and owner
for publication. Otherwise run only read-only intake. Triggering a reviewer,
editing, validation, committing, pushing, replying, and resolving each require
appropriate authority. No worker publishes.

## Round

Commands assume cwd is the skill directory.

| Step | Procedure | Required output |
|---|---|---|
| 1 — Request review (authorized owner) | Run `pwsh ./scripts/02-check-review-status.ps1 -PrNumber <n>` first. Capture `LatestCopilotReview.submittedAt` from raw JSON (PowerShell may rebind the ISO string), and check `CopilotPending`. If pending, skip the trigger; otherwise, with authority, run `pwsh ./scripts/01-request-review.ps1 -PrNumber <n>` and require verified pickup. If GitHub specifically reports that Copilot isn't a valid reviewer, use the single-iteration fallback: skip step 2 and pass `-SingleIteration` in step 9. | Baseline, pending/trigger or specific unavailable state. Without trigger authority, report what can be checked; do not infer fallback. |
| 2 — Wait for review | Poll step 1's status script about every 3 minutes, up to 20 minutes. Require both a newer `submittedAt` than baseline and `ReviewAtHead: true`. | Current review or a timeout. Do not generate or push a change just to obtain a review. |
| 3 — Inventory | Run `pwsh ./scripts/03-list-open-threads.ps1 -PrNumber <n> -MetadataOnly -IncludeResolved` and the [gh-aw intake](gh-aw-intake.md). Identify publisher and scope before fetching selected bodies. | Snapshot, per-producer coverage, and candidate thread/report references. Security remains metadata-only/manual. |
| 4 — Independently validate | Check **every** finding in verified current reports against the exact source and its contracts, regardless of severity or presentation. Apply the [intake](gh-aw-intake.md#independently-disposition-every-current-finding) and [triage criteria](03-triage-criteria.md). | Finding and aliases, current source evidence, disposition or evidence gap. |
| 5 — Apply authorized repairs | Route one bounded, validated repair per canonical finding to a [suitable domain agent](gh-aw-intake.md#bounded-repair-and-publication). Limit parallel repairs to five with disjoint file scopes; reconcile conflicts before validation. | Files changed, disposition, evidence/results and remaining gaps. No publication. |
| 6 — Validate | Discover and use applicable repository commands from repository instructions, build/test docs and recent CI. Run within the validation scope; record any gaps. | Exact commands, scope and pass/fail results. |
| 7 — Commit + push (authorized owner) | Recheck the intended parent and authorized scope. Create one focused commit per round, with repository-required trailers; push only with authority. | Pushed SHA, or local-only disposition if not authorized. |
| 8 — Reply + resolve (authorized owner) | Recheck snapshot, version and disposition. Use `pwsh ./scripts/08-reply-and-resolve.ps1 -ThreadId <id> -Body <text>` for authorized inline replies; add `-NoResolve` when resolution isn't approved or work remains. For approved Conversation-only replies use [Conversation disposition](gh-aw-intake.md#bounded-repair-and-publication), not the thread script. | Reply citing the finding, source/evidence and pushed or checked SHA. Escalated/incomplete threads stay open. |
| 9 — Verify convergence | Re-run `02-check-review-status.ps1` plus the [gh-aw coverage check](#gh-aw-conversation-check). In normal mode require current Copilot review at head with no new findings; single-iteration skips only the stale Copilot review checks. | Both checks pass, or explicit pending/unavailable/manual hand-off. |
| 10 — Optional cleanup after convergence | Use `pwsh ./scripts/10-cleanup-outdated.ps1 -PrNumber <n> -DryRun` only to inventory candidates. Never batch-resolve merely because threads are outdated. Apply the specific authority and current disposition check in step 8 to any remaining thread. | No unapproved resolutions. |

Use the standard bounded task return contract: `status` (`complete`,
`partial`, or `blocked`), `next_action`, and `needs_extension_minutes`
(zero if none). A five-minute budget is typical, with up to 20 minutes for
step 2 and longer validation as needed. Extend only when partial with a
specific next action; narrow scope rather than repeatedly extending.

## gh-aw conversation check

Follow the [gh-aw intake and coverage check](gh-aw-intake.md) at steps 3
and 9. Use the thread check's `HeadOid` for step 9 and verify the live head
and base again before claiming convergence. New or changed report versions
or evidence go back to intake. Recheck pending runs within budget. Required
pending, unavailable, incomplete or manual-gated work prevents a clean claim
and cleanup; report it with the known run and owner. Include `HeadOid`,
`LatestCopilotReview.commitOid` and `submittedAt`, thread disposition status
and per-producer coverage when reporting convergence or a hand-off.

## Recovery

- A re-request must pick up a new `copilot_work_started` event; HTTP or CLI
  success alone is not enough. See [API quirks](api-quirks.md).
- On restart snapshot the live head/base, latest submitted Copilot review,
  open threads, verified publications and local changes. Discard dispositions
  or drafts whose evidence changed.
- A reopened thread returns to independent validation. `isOutdated` is not
  `isResolved`, proof of a fix, or permission to post or resolve.
