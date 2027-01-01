# Hosted Localization review

The minimal 30-line `workflow_call`
[controller](../../.github/workflows/ghaw-pr-localization-controller.yml)
invokes [ghaw-pr-localization.lock.yml](../../.github/workflows/ghaw-pr-localization.md)
directly after successful same-repository `PR CI`. No `workflow_dispatch`,
polling loop, or `mcp-scripts` server exists.

`jobs.prepare` admits exact-head `PR CI`, checks whether customer-facing `.resw`
or WTA `.yml`/`.yaml` resource files changed, plans full/delta/skip incremental
checkpoints, and uploads a trusted admission artifact. `pre-agent-steps`
rechecks the admitted CI attempt, stages `ci-scope.json`, runs deterministic
`verify-localization.ps1` (`localization_checks.ps1`) on committed resource
snapshots to write `deterministic-checks.json`, and materializes `ROLE.md`,
`SKILL.md`, `review.patch`, `comparison.patch`, `base/`, and `head/` onto the
read-only mount `/tmp/gh-aw/localization-review:ro`.

The [ensure-localization skill](../../.github/skills/ensure-localization/SKILL.md)
owns the portable file checks. The [Localization agent](../../.github/agents/localization.agent.md)
is supplied as read-only text (`ROLE.md`) rather than registered with its
standalone repair tools. The hosted specialist never edits resources or writes
PR branches.

The native `gh-aw` Copilot engine delivers the completed Markdown
[report](../../.github/workflows/shared/localization-summary.md) via
`publish_localization_review`. After positive threat detection,
`publish-localization-review.mjs` verifies live PR identity, publishes inline
review threads (`publishReviewThreads`), and upserts the
`<!-- ensure-localization -->` checkpoint comment.
`require_localization_publication` fails visibly if an admitted agent succeeds
without publishing.

## Review-loop intake

Use the completed `Localization review` check on the exact PR head. Verify the
GitHub Actions check app and the linked controller run's workflow path
(`.github/workflows/ghaw-pr-localization-controller.yml`) and attempt. The
controller sets check `external_id` to
`ensure-localization:v1:<controller-run-id>:<attempt>:<state>`.
Only `complete` with a successful check and controller run indicates a fresh,
validated full or delta report. The required snapshot step must succeed with
`PASS` or `FIXABLE` even when inference is skipped; a missing or failed
snapshot is `incomplete`. Neither `skipped` nor `incomplete` authorizes intake
of a new report. `complete` does not mean there were no findings.

When consuming the bot-authored Conversation checkpoint, require the matching
`<!-- ensure-localization -->`, exact `reviewed-head`, expected
`comparison-base`, `<!-- review-state: complete -->`, and
`<!-- gh-aw-review-run: <controller-run-id>:<attempt> -->` header. The
controller publishes the check only after checkpoint publication succeeds and
the live PR still matches the reviewed head and base. Do not substitute an
arbitrary review comment or a worker's diagnostic artifact.
