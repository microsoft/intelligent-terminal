# Performance PR review

Review changes affecting rendering, typing, tab/pane interactions, WTA sessions,
repeated work, memory and CI cost. The hosted workflow reports findings; it
does not edit product source or push to the PR.

## Ownership

| Owner | Responsibility |
| --- | --- |
| `performance` agent and `performance-review` skill | Source investigation, severity, remediation advice and the Markdown summary template. |
| Report worker | Read-only source and native evidence review; submits one bounded Markdown report. |
| Controller | Same-repository, non-draft PR gating, immutable scope and delivery of the agent-written Markdown. |
| [Workflow helpers](../../.github/scripts/ghaw-pr-performance) | CI receipt validation, report transport and workflow contract tests. |
| Original reviewer | Decide how to address findings and validate any subsequent changes. |

The agent supplies the findings table and checks. No script builds a second
findings summary.

CI warning level does not set review importance. The reviewer starts from the
PR diff and affected callers, uses diagnostics as evidence, and reports only
introduced or worsened HIGH/MEDIUM costs as findings. LOW advice and unchanged
baseline warnings are grouped in checks, not repeated as a diagnostic backlog.

**Hosted Performance review never builds or tests.** It consumes existing
evidence from successful PR CI for the exact reviewed head. Recommend small,
behavior-preserving remedies when supported by the evidence and hand off broad
or uncertain changes. The standalone agent and skill retain their existing
capabilities for callers that explicitly authorize edits.

## Workflow

1. The controller starts only after `PR CI` completes successfully for the
   current head of a non-draft, same-repository PR targeting the default branch.
   Failed, cancelled, pending, stale and foreign CI results cannot launch review.
   Fork PRs are skipped and
   do not dispatch a guidance worker or publish a performance report.
   It loads its scripts from GitHub's automatic `github.workflow_sha` revision,
   independently of the PR's age. For eligible PRs it fetches the immutable head,
   resolves the merge base from the PR's recorded base and skips agent execution
   when no performance-sensitive source changed. No commit ID is hardcoded.
   Controller and worker use the default-branch workflow revision. Admission
   reuses the security workflow's CI identity and unchanged-definition checks.
   The native jobs are a same-repository reusable workflow so GitHub records
   their immutable revision. Admission checks that revision and its helper
   definitions, merge parents, successful native jobs and original default-target
   context. Mutable PR associations alone do not prove which CI ran.
   PRs changing CI implementation require manual review, not self-attested CI.
   Documentation-only PRs excluded by PR CI do not start this review.
2. The worker inspects source and callers using immutable source snapshots,
   the admitted AI patch, and checked native evidence on a read-only mount.
   The workflow checkout remains on its trusted revision; shell, GitHub and
   edit tools are disabled for the agent.
3. The worker uses `submit_performance_report` to submit the shared Markdown
   template, including when there are no actionable findings. After successful
   threat detection, a trusted job accepts exactly one bounded report with no
   ingestion errors and uploads it with the admitted head. The job has no
   repository write permission.
4. The controller checks execution and the artifact's head, then delivers the
   agent's findings with execution links. It does not create a new findings table
   or insert per-finding validation claims.

The controller dispatches only `ghaw-pr-performance.lock.yml`, passing ordinary
pull-request context. The worker independently verifies the live PR identity,
immutable revisions and same-repository status before preparing evidence.

## CI performance evidence

PR CI retains head/run/attempt-bound raw C++ and Rust diagnostics alongside its
normal production builds and unit tests. C++ reuses those Debug outputs for
`PerformanceAnalysis=Extended` / `ClangTidy`, bounded to 20 changed production
inputs, 2,000 changed lines and three directly declared projects. Evaluated
membership is checked; unsupported/shared-header consumers remain explicit
coverage gaps. Changed WTA Rust inputs use the same size bound and the existing
`cargo wta-perf-extended` Windows-target alias after build/tests, with the same
target outputs. Unchanged languages and dedicated test-only changes skip the
extra analyzer invocation.

CI keeps shallow checkouts. A read-only API job resolves the immutable merge
base, then each build job fetches that one commit before executing PR code.
The analyzer itself does not fetch or receive fetch credentials. Receipts bind
the comparison base as well as head/run/attempt so a different scope is rejected.
CI analysis tools are checked out from the recorded native-workflow revision,
not inferred from a later PR target change.

Performance warnings remain advisory: the C++ analyzer explicitly uses
`ClangTidyExtraArgs=-Wno-error` without changing the normal build's warning
policy. The extra CI Clippy pass disables the default Clippy group, enables
the official `clippy::perf` group and retains the alias's individual extra
checks. `clippy::correctness` remains fatal; normal build/test checks are
unchanged. Rust compiler diagnostics may still accompany the lint output and
are not automatically performance findings. Compiler/parser errors, missing
tools and analyzer execution failures still fail CI and prevent review kickoff.
The reviewer reads those receipts and logs without running the tools again.
Report the actual producer attempt, scope and gaps. A skipped analyzer is
not a clean result. Compare source and callers against the base rather than
claiming a paired analyzer run or treating a head warning as a regression.

The worker checks CI identity again and downloads only matching performance artifacts
before inference, then confirms run/attempt identity again. Missing, stale,
failed or malformed evidence stops admission rather than looking clean.
Before inference, the existing collector uses immutable Git change hunks and
native diagnostic locations to write `pr-diagnostics.json`. Only warnings
overlapping added/replaced PR lines enter that default input; duplicate
emissions are removed. Excluded counts stay visible without repeating the
backlog text, and original raw logs remain unchanged.

This is input scoping, not a severity classifier or proof that outside-line
warnings are unrelated. The agent reviews changed callers and can retrieve
relevant raw diagnostics when a change worsens an unchanged implementation.
It does not read or re-triage the full excluded backlog by default.
The agent inspects selected warnings in source, compares with the original base and
continues intelligent diff/caller review even with no diagnostics. Head-only
warnings do not establish a newly introduced regression or a HIGH finding.

## Review coverage and recovery

Review coverage includes relevant C++, XAML and Rust changes. Findings require
an introduced, unintended cost in an affected scenario. Negligible or
intentional work belongs in checks/exclusions, not filler finding rows.

After a completed report, AI source review can start at its reviewed head
when the comparison base is unchanged and the checkpoint is ancestral.
The agent reads the prior report as evidence and carries forward findings and
coverage gaps that still apply, and reads current CI diagnostics rather than
limiting evidence to changed lines in the incremental patch. A head with no
in-scope diff skips AI and retains the published verdict. The controller
requires successful worker preparation and a skipped agent for that path.
It publishes a head-specific check, not a new review or checkpoint. Full and
delta reviews require successful preparation and actual Copilot execution,
not just a green job. Missing, incomplete or incompatible checkpoints use
full AI review.

The controller retries transient 502/503/504 responses from read operations at
most twice and briefly re-reads delayed completed agent-step metadata. It does
not retry uncertain worker dispatches. A cancellation conflict is accepted only
after confirming that the worker completed; failed execution still fails.
Worker preparation also retries its metadata read before applying the unchanged
immutable PR-identity checks.

## Reporting

The controller updates only its own marked `github-actions[bot]` comment.
The report job packages the collected Markdown without rendering a replacement;
`noop.message` is not the report transport. Fork PRs do not run this workflow.
Numeric run/attempt markers prevent an older rerun from replacing a newer
report, including when duplicate marked comments exist: the greatest recorded
run/attempt determines freshness and the update target. It checks the live head against the worker's recorded head before
delivery and suppresses mentions in the Conversation copy. The machine contract
uses `<!-- ghaw-pr-performance -->`, `reviewed-head`, `comparison-base`,
`review-state` and `ghaw-pr-performance-run` markers, and the `Performance review`
check name.
`Performance · Review` leads with the outcome and next action, then the Full
or Delta AI range and controller link. Findings stay visible;
checks, CI and worker evidence are expandable. Completion is not a clean verdict:
the controller does not infer finding counts from prose or optional inline
nominations.

The checkpoint records the immutable source actually reviewed. A failed
controller, cancelled or unsuccessful worker, or missing or invalid summary
does not advance the checkpoint. A published failure has a non-green check and
run summary. It leaves any completed Conversation checkpoint intact for later
delta reuse; if none exists, the Conversation report is marked incomplete.
These outputs withhold the worker's draft and no inline threads are posted.
Inspect the linked worker's artifact
for any partial findings, if retained. A stale head or base prevents replacing
the Conversation report.

Summary artifacts must be bounded, regular UTF-8 files, not symlinks/reparse
paths. Missing or unreadable required summaries and failed delivery do not
produce a green check. A successful workflow check means execution/delivery
completed; action-required delivery also fails the controller's publishing step.
It does **not** mean any remediation was applied or validated.

Review jobs can be superseded, but report publication runs in a separate
per-PR concurrency group with `cancel-in-progress: false` and `queue: max`.
The publisher checks freshness and the live head inside that group, covering
the final comment read/write interval. This serializes cooperating publishers;
it is not API compare-and-swap and does not coordinate older workflow revisions
that used a different group.

## Local workflow-contract checks

```powershell
node --test .github\scripts\ghaw-pr-performance\tests\*.test.mjs
gh aw compile ghaw-pr-performance --validate --no-check-update
actionlint -shellcheck= -pyflakes= -ignore 'unknown permission scope "copilot-requests"' -ignore 'unexpected key "queue" for "concurrency" section' .github\workflows\ghaw-pr-performance-controller.yml .github\workflows\ghaw-pr-performance.lock.yml
```

The separate `performance-transport-tests.yml` workflow exercises summary
collection, artifact download and publication with local API sinks on Linux.
These automation checks do not run inside the reviewer or validate remediation.

To exercise the CI producer with real Windows Clang-Tidy and Clippy, run
`node --test build\scripts\ci-performance-analysis.test.mjs` from a VS x64
developer shell with `PERFORMANCE_NATIVE_PROOF=1`. For nested local worktrees,
set `PERFORMANCE_NATIVE_FIXTURE_ROOT` to a `Generated Files` directory beneath
only one repository `.cargo` configuration; nested Cargo array aliases merge.

## Historical evidence

The [October 14 trial](https://github.com/yeelam-gordon/ghaw-pr-performance-private-20261014/pull/1)
proved the previous native-tested implementation's agent, three Windows gates,
exact-tree publication, bot result and cleanup. The model also promoted
uncalled allocation advice to HIGH; that observation remains recorded.

That trial used a synthetic one-test library and Luna test-model overrides.
It does not prove production performance, Auto selection or the current
report-only handoff. Historical artifacts are not rewritten.
