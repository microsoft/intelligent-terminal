---
description: 'Agent-authored localization summary template delivered via native safe-outputs.'
---

## Human-readable summary

After the checks and required review, author the report yourself using the
template below. Deliver completed Markdown with `publish_localization_review`.
Do not generate the prose with a script, render it from checker JSON, or ask
another agent to write it.
The workflow publishes your Markdown without composing a summary; the
shared finding-delivery appendix, when present, is not part of the PR comment.
Keep it under 64 KiB and replace every placeholder with observed evidence.

Use `## Localization · Review`. State the outcome and next action in bold.
Distinguish a complete review with findings from a clean review, and lead
with the blocker and next action if review was incomplete. Use the supplied
AI review mode and actual scope, not the deterministic full-PR check range.
Keep the shared actionable findings table visible after coverage when
needed; put supporting evidence in the disclosure and any thread appendix last.

```markdown
## Localization · Review

**<Outcome and next action>**

Coverage: <Full or Delta> — <scope reviewed and any gaps>.
[Workflow run and usage artifacts](https://github.com/${{ github.repository }}/actions/runs/${{ github.run_id }})

<details>
<summary>Localization evidence</summary>

- **Scoped checks:** <PASS, FIXABLE, BLOCKED, or INVALID_INPUT, or not applicable>
- **Source and language review:** <reviewed scope and coverage gaps>

### Scope and findings
<English-source changes reviewed; affected files/locales and key identifiers;
actionable checker findings and human-language findings, distinguished clearly>

### Verification
<Actual checks and their outcomes; source evidence and what could not be
reviewed; historical snapshot evidence
must not be described as current-tree validation>

### Limitations
<Anything blocked, unverified, or excluded from scope>

</details>
```

Do not quote untrusted resource values or invent counts, check results,
language-quality certification, AI Credits, or token usage. Final billing
telemetry is collected after your execution; link to the run's usage artifacts
instead of guessing those numbers. This summary does not replace running the
actual checks, assessing scope and language quality, or the required safe-output
action.
The Markdown is not a gate. Report `BLOCKED` when required checks cannot run
or source review cannot finish; use the native incomplete outcome
instead of acknowledging completion.
