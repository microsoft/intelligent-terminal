# Localization review and repair

The [controller](../../.github/workflows/ghaw-pr-localization-controller.yml)
plans same-repository reviews after successful `PR CI` for the live head. The
detached worker checks the exact CI run and attempt again before inference.
**Full** starts at the PR comparison base;
**Delta** starts at the previous reviewed head and carries forward applicable
findings and limitations. When no in-scope files changed since that review,
the check retains the prior verdict without claiming a fresh AI review.
Native verification still covers the full PR when resources changed.

The [ensure-localization skill](../../.github/skills/ensure-localization/SKILL.md)
owns portable file checks and can run without Actions or a PR. The workflow
owns the [PowerShell sandbox setup and native verifier](../../.github/scripts/ghaw-pr-localization):
the worker loads them from the trusted workflow revision, and the controller
uses the native verifier from its trusted checkout for snapshot-only checks.

The [Localization agent](../../.github/agents/localization.agent.md) owns
repair. It invokes [Localization Verifier](../../.github/agents/localization-verifier.agent.md)
as a separate, read-only agent in fresh context. Both use `ensure-localization`,
but the verifier independently derives the expected scope and cannot edit or
delegate. Commit subjects still end in `[localization-expert]` so the
controller can recognize completion commits across versions.

The [worker](../../.github/workflows/ghaw-pr-localization.md) writes the
[summary](../../.github/workflows/shared/localization-summary.md) for Actions
and PR publication. `Localization · Review` means read-only; `Localization · Repair`
means edits were prepared, not necessarily pushed. The bold outcome and next
action precede coverage and any actionable findings. Expand **Localization
evidence** for scoped keys, checks, independent review, changes and limitations.

The summary does not authorize a write. Missing checks or independent review
mean incomplete work, not a clean result. If the worker fails, Actions reports
the failure instead of publishing its draft; look for diagnostics in the
worker run's `localization-summary` artifact. Only a successful worker with
validated revisions can update the PR checkpoint. Its four machine-readable
lines precede the heading; the optional thread appendix is not part of the
published PR summary.
