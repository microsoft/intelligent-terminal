# Intelligent Terminal PR Security review

The [hosted Security review](../../.github/workflows/ghaw-pr-security.md)
checks immutable PR diffs affecting product code, WTA, build and package
logic, or GitHub automation. Its public check is **Intelligent Terminal
Security Review**. It complements ordinary Copilot review with a consistent
trust-boundary review and matching C++ and Rust CodeQL warning evidence.
There is no paired real-PR evidence that it detects more findings.

## Admission and evidence

The minimal 30-line `workflow_call`
[controller](../../.github/workflows/ghaw-pr-security-controller.yml) invokes
`ghaw-pr-security.lock.yml` directly after successful same-repository `PR CI`.
No `workflow_dispatch`, polling loop, custom Copilot CLI driver, or
`mcp-scripts` server exists.

`jobs.prepare` admits applicable, non-draft same-repository PRs in public
repositories only after successful exact-head `PR CI`, verifies unchanged CI
definitions, resolves the immutable comparison merge base and guide-mode scope,
and uploads a trusted admission artifact. `pre-agent-steps` binds hosted
read-only report tools on `security.agent.md` and pre-stages immutable `base/`
and `head/` snapshots, `ai-review.patch`, `security-scope.json`,
`security-findings-template.json`, and downloaded exact-head CI CodeQL
`findings.json` (`ci/cpp/findings.json`, `ci/rust/findings.json`,
`ci/identity.json`) onto `/tmp/gh-aw/security-review:ro`.

The native `gh-aw` Copilot engine runs the `security` agent and `pr-security`
skill in `guide` mode and submits `report_json`, `summary_markdown`, and
`warning_dispositions_json` via `publish_security_review`. After positive
threat detection, `publish-security-review.mjs` validates the structured report
and CodeQL warning dispositions, rechecks live PR identity, publishes inline
review threads (`publishReviewThreads`), upserts the `<!-- ghaw-pr-security -->`
checkpoint comment, and records the `Intelligent Terminal security review`
check run. `require_security_publication` fails visibly if an admitted agent
succeeds without publishing.

## CodeQL warning decisions

PR CI owns the collector (`build/scripts/ci-security-analysis.mjs`) and
accepted-warning baseline (`build/config/codeql-accepted-warnings.json`).
CodeQL uses `none` analysis; compilation and unit tests are separate required
CI steps. C++ no-build analysis does not reproduce all build-specific defines
or generated-code coverage. PR-diff filtering is disabled so the agent can
classify existing and unrelated warnings, not just changed-line warnings.
Packaged local tests and feature/UI suites are not part of this unit-only CI.

The bounded warning reader retains analyzer metadata and stable warning IDs,
not raw diagnostic text, code snippets, or code flows. The agent accounts for
each active high or medium warning with a proposed `fix` or `ignore`, a reason,
PR relevance, and a suggested owner action. The complete decisions are
retained as `security-ci-warning-dispositions.json` and bound to the report
by digest. A changed-line flag is a navigation hint, not a relevance verdict.

An `ignore` proposal does not suppress a warning. The owner-approved baseline
suppresses only exact reviewed instances with matching analyzer version,
metadata, fingerprint, and immutable source bindings. Suppressed records and
reasons remain distinguishable from active warnings. A warning is not
automatically a Security finding; the reviewer traces immutable source
before reporting an introduced regression. Neither zero warnings nor passing
PR CI proves that a Security review completed.

## Report and publication

Hosted Security uses the [portable skill](../../.github/skills/pr-security/SKILL.md)
in `guide` mode. Complete diff paging, matching CI warning coverage, an
accepted structured report and authored Markdown, and one canonical
completion signal are required. The hosted profile exposes evidence reads
and report submission, not repair tools. The report offers remediation and
validation advice; it does not carry patches, source edits, commits, pushes,
or claims of repair validation. Other callers retain the skill's separate,
explicitly authorized repair contract.

The worker validates the report and checks PR freshness before uploading
one artifact consumed by both the detector and the controller. The
detector attests the exact report without a patch input. The controller
requires the worker's validation, freshness and upload steps to have
succeeded, and verifies the detector proof, CI warning bindings, and live
PR identity before publishing the SHA-labelled comment, eligible inline
threads, and review status. A failed or incomplete review does not
advance the checkpoint. An unresolved HIGH finding in a completed review
still reports **Changes required**.

The worker rechecks public same-repository eligibility before inference and
again before releasing the artifact for detection. A native pre-detection
hook stages the exact validated report as untrusted evidence on the read-only
detector input mount. The worker attests unchanged report bytes, successful
original execution, a warning-free verdict, and explicit successful native
conclusion. A separate normalized safe-output job must also succeed on the same
attempt, accepting one completion marker and one canonical `noop`, without
normalization errors or incomplete output. The controller checks the run,
attempt, source jobs, and report digest. The reporting job has
PR write access, not contents write access; the check status job separately
has checks write access. Human comments are not replaced.

The canonical `security-publication-<controller-run-id>-<attempt>` artifact
contains the scope, findings JSON, authored Markdown, status, and CI warning
dispositions. The findings have `mode: "guide"`, `patch: []`, and no proposed
repair dispositions. The comment retains `<!-- ghaw-pr-security -->`, the
full `reviewed-head` and `comparison-base` markers, and
`<!-- review-state: complete -->`. The
[PR review loop](../../.github/skills/copilot-pr-review-loop/references/workflow.md#gh-aw-conversation-check)
checks publication provenance; approved human reviewers handle Security
findings before any caller-authorized repair.

## Maintainer checks

The portable validator and CI evidence contract live under
`.github/skills/pr-security/scripts/`. Hosted transport, driver, and
publication helpers live under `.github/scripts/ghaw-pr-security/`.
The pinned gh-aw v1.4.8 detector streams its native transcript to Actions
logs for this **public-only** path. Live logging uses registered Actions
masks only; unregistered values may appear even when later artifact
redaction removes them. Do not review confidential material, send secret
values to the tools, or include raw CLI output or logs in the report. The
driver still emits validated report metadata and numeric usage rather than
its raw CLI transcript, and the setup's Copilot session-state copy targets a
directory outside the agent artifact. The controller uploads only the
validated handoff.

```powershell
node --test .github\skills\pr-security\scripts\security-review.test.mjs
node --test .github\scripts\ghaw-pr-security\tests\*.test.mjs
gh aw compile ghaw-pr-security --no-check-update
gh aw validate ghaw-pr-security --no-check-update
```

These are local contract checks, not a hosted run or proof of live
publication. Historical repair runs exercised an earlier architecture and
do not establish acceptance for the report-only workflow.
