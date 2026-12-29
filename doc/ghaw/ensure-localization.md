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

The [Localization agent](../../.github/agents/localization.agent.md) is the
only reusable profile. The hosted worker repairs first and then runs its
`localization-verification` projection in a fresh native task. The projection
can inspect files and search, but cannot run shell commands, edit, or
delegate. It uses `ensure-localization` to derive expected scope from the
original patches on a read-only mount, not the repairer's key list.

The local `localization` selector still supports repair. The old standalone
`localization-verifier` / `Localization Verifier` selector and profile path
are removed, not aliases. For standalone verification, start a fresh caller
with only file inspection and search tools and ask it to follow
`ensure-localization`'s Independent verification procedure with the original
patch and final checker evidence. Do not select ordinary `localization`
without a runtime tool restriction and assume read-only access.
Commit subjects still end in `[localization-expert]` so the controller can
recognize completion commits across versions.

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
