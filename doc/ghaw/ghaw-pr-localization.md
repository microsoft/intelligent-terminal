# Hosted Localization review

The [controller](../../.github/workflows/ghaw-pr-localization-controller.yml)
admits same-repository reviews after successful `PR CI` for the live head. It
runs deterministic, read-only checks on committed resource snapshots across
the full PR diff. Findings such as placeholder or key mismatches are reported
as `FIXABLE`; missing optional checker coverage is a gap to investigate, not
a reason to declare the scope unrelated. Formatting-only changes can skip
inference; translator context changes cannot.

The [worker](../../.github/workflows/ghaw-pr-localization.md) verifies the
exact CI run and attempt before inference. It retains the trusted workflow
checkout and fetches the PR ref only as Git objects. A fetched head that
differs from the admitted SHA stops review. **Full** starts at the PR merge base;
**Delta** starts at the last report-only checkpoint and carries forward
applicable findings and limitations. Legacy repair checkpoints are not review
baselines. If no in-scope files changed since the checkpoint, the check retains
the prior verdict without claiming a fresh review of the current head.

The [ensure-localization skill](../../.github/skills/ensure-localization/SKILL.md)
owns the portable file checks. The hosted worker reads the trusted Localization
role and skill, uses the checker through a bounded snapshot tool, and reviews
the immutable resource patches once. The same tool can read selected resource
values and comments from the admitted snapshots, rather than from the trusted
workspace. Exact-head CI inventories changed/deleted
English keys and affected tracked counterpart files; tracked is not proof of
shipment. Localized-only
changes are still compared to their source. The hosted specialist does not
edit resources, create patches, or write PR branches.
The [Localization agent](../../.github/agents/localization.agent.md) is supplied
to the hosted reviewer as read-only text, not registered with its standalone
repair tools. It still supports caller-authorized repair when invoked locally.

The [report](../../.github/workflows/shared/localization-summary.md) begins
with `Localization · Review`. A completed report can be clean or contain
actionable findings. Missing required source or checking evidence is incomplete, not
clean. Delivery of `localization-summary-<worker-attempt>` requires positive
detector results for the same native report payload. Inspect
`localization-draft-<worker-attempt>` for incomplete diagnostic drafts.
The detector-gated delivery job, not the generic safe-output processor,
supplies the completed report. Missing delivery remains incomplete.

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
