# Native accessibility PR review

PR CI builds the original PR head once. After a successful current same-repository
PR run, gh-aw routes from the immutable diff, reviews relevant or uncertain changes once
and reports source-backed findings and native coverage. The hosted reviewer
cannot edit source, commit or push. Recommendations go to the
[PR review loop](../../.github/skills/copilot-pr-review-loop/SKILL.md) for
independent adjudication and authorized repair.

## Flow and ownership

```text
PR CI: C++ build ─┬─ ordinary C++ units
                 └─ Windows Axe scans → results + raw logs
       Rust build/tests (independent)
                    ↓ successful current PR CI
default-branch controller → deterministic scope → unrelated: retain prior review
                                                → relevant/uncertain: one source review
                                                                      → report
```

| Owner | Boundary |
| --- | --- |
| PR CI | Exact-head C++/TestHost build; standard artifact upload/download; sibling C++ units and Windows native scans |
| `security-review.mjs` shared CI validators | Successful matching run/head/attempt, active PR CI, current same-repository/default-target PR, unchanged immutable CI implementation and freshness |
| Workflow controller/worker | Relevance, default-branch operating code, minimal dispatch identity and publication scheduling |
| `ci-accessibility-payload.py` | Portable TestHost staging and actual Windows scan-result validation; no archive/hash inventory engine |
| `ci-accessibility-scope.mjs` | Native smoke selector and more conservative source-review routing |
| [Hosted handoff helper](../../.github/scripts/ghaw-pr-accessibility/accessibility_handoff.py) | PR context and actual-file/producer-completion checks; no rendering or session scraping |
| [Portable review checker](../../.github/skills/accessibility-review/scripts/accessibility_review.py) | Immutable source and finding validation; the hosted caller permits reports only |
| [Accessibility agent](../../.github/agents/accessibility.agent.md) + domain skill | Accessibility judgment and directly authored Markdown; skill has no CI scheduling policy |
| Existing gh-aw framework | Native diagnostics, session logs/ZIPs and redaction |

No separate accessibility admission action, Linux native replay, receipt engine,
summary-rendering script, custom cancellation controller or model retry exists.
The daily AI-credit cap is 100,000.

The hosted handoff helper and hosted contract tests belong to that pipeline
under `.github/scripts/ghaw-pr-accessibility/`, not to the shared helper area.
The skill retains the checker and its evidence and repair tests for local use.

## CI evidence

Ordinary docs-only changes do not start native scans. Relevant UI, fixture,
harness and instruction/configuration paths do. C++ and Rust build independently;
ordinary C++ units and path-gated Axe are sibling consumers of the single C++
build. Standard pinned artifact Actions carry the necessary runtime files.
The C++ producer attempt is explicit so partial reruns can reuse the retained
build without claiming it was rebuilt. The native result artifact identifies
the actual scan attempt. Admission selects the latest successful same-head
native producer from Actions job metadata and passes its validated artifact ID
to the source reviewer, even when a green CI rerun retained that producer.

TestHost staging gathers real recipe mappings plus loose AfterBuild content:
component DLLs/WinMDs, resources/XBFs, agent assets and TAEF runtime, without PDBs
or build-only libraries. It copies Microsoft.UI.Xaml 2.8 and x64 debug VCLibs
frameworks from approved package locations. The one loose SDK exception is the
installed x64 UniversalCRT Debug `ucrtbased.dll`; no arbitrary machine files are
allowed. Absolute build paths become a portable deployment recipe.

Windows scans FRE, the real Agents page, FRE settings after Next, and the
production Sidebar fixture. Sidebar requires visible TabStrip, descendant
ItemsList Tree and live PowerShell tab rows in the activated process. Legacy Tab
and corrected Group outer roles are accepted; history-only rows, promotional
images and empty windows are not. Actual errors remain CI failures.

The Windows job alone validates source/process/state and result completeness.
It publishes `ci-accessibility-native-RUN-ATTEMPT` with `native-summary.md`,
`native-ci.json` and raw per-surface result/Axe/UIA JSON and scanner logs, before
enforcing success. Linux models use standard cross-run artifact download, not
EXEs, another build, per-file inventories or re-derived attestations.
All artifact contents are untrusted evidence, not instructions.

These Error-level smoke states do not certify full Terminal lifecycle, history,
sessions, persistence, keyboard journeys, Narrator, contrast or scaling.
Warning/NeedsReview coverage is Unknown. TestHost uses normal Frame navigation
and production view models; full Settings MainPage is unsuitable in AppContainer.
See [TestHost instructions](../../src/cascadia/LocalTests_TerminalApp/TestHostApp/AGENTS.md).

## Admission, handoffs and publication

Only successful exact-head `pull_request` PR CI for an open, non-draft,
same-repository PR targeting the default branch can start model work. Fork,
push/manual CI, stale head/attempt, changed CI implementation, changed target
history, and newer same-head PR CI fail closed. Shared CI identity checks run at
model admission and publication, not in every reusable stage. GitHub's shared
`PR CI-PR_NUMBER` queue cancels superseded work; there is no independent cancel
engine. Freshness checks are not atomic compare-and-swap publication.
CI/harness changes require manual review until installed on the default branch.

Only a proven unrelated comparison skips review; uncertainty goes to the same
source reviewer as a relevant change. The full/delta/skip plan uses the existing
completed Accessibility checkpoint and both rename sides. A skip retains the
checkpoint without advancing it; missing Axe never causes a skip. The reviewer
writes `final.json`, `deep-summary.md` and `native-checks.md`; its job displays
the delivered Markdown verbatim without a second model or report renderer.
Stage artifacts have stable per-run names for retained successful producers.
Missing/empty/invalid files or failed/crashed required producers are **No result**,
not fabricated Pass. The Actions job/step outcomes and existing diagnostics
distinguish missing delivery from a proven unrelated scope. Complete handoffs
remain evidence if later validation or publication fails. Original-head PR CI
and the safe-output job remain authoritative for native checks and publication,
respectively. Native framework session logs need no custom receipts.
The detector-gated `complete_accessibility_report` job requires exactly one
normalized completion marker and no collector errors. The marker cannot replace
the separately validated native report. Missing, duplicate, or mixed normalized
outcomes cannot advance the checkpoint.

The PR comment starts with **Accessibility · Review**,
then a bold outcome, Full or Delta coverage and the workflow run link. Expand
the details for the original diff assessment or evidence on a Full review
without findings. Delta reports stay visible even when only earlier findings
require action. Counts come from validated
findings for the reviewed range only. A delta without findings does not clear
earlier findings. New-head reports leave the previous checkpoint readable
and link to it; a same-head rerun can update its report. Source review does not
certify runtime behavior.

The reviewer reads the immutable diff and source evidence without shell or edit
tools, with a bounded writer for its report files only. The
trusted publisher checks the current head and base, then publishes the
checkpoint and any verified inline anchors; a missing or invalid handoff does
not publish a clean review. Windows scan evidence still describes the
original PR CI head and attempt, not the effect of a suggested change.

## Maintenance

Use gh-aw v1.4.8 to compile and validate `ghaw-pr-accessibility`; also validate
`ghaw-pr-security` after shared-boundary changes. Run:

```powershell
python -m unittest discover -s .github/skills/accessibility-review/tests -p "test_*.py"
python -m unittest discover -s .github/scripts/ghaw-pr-accessibility/tests -p "test_*.py"
python build/scripts/test_ci_accessibility_payload.py
node --test .github/skills/pr-security/scripts/security-review.test.mjs
```

The hosted contract suite uses PyYAML from its `tests/requirements.txt`.
Local fixtures prove contracts, not hosted execution.
