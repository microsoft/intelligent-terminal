---
description: 'Agent-authored localization summary, uploaded unchanged for the controller to publish.'
pre-agent-steps:
  - name: Reset localization summary
    shell: pwsh
    run: |
      $ErrorActionPreference = 'Stop'
      $path = '/tmp/gh-aw/agent/localization-summary.md'
      [IO.Directory]::CreateDirectory([IO.Path]::GetDirectoryName($path)) | Out-Null
      [IO.File]::WriteAllText($path, '')
post-steps:
  - name: Require localization summary before publication
    shell: pwsh
    run: |
      $ErrorActionPreference = 'Stop'
      $path = '/tmp/gh-aw/agent/localization-summary.md'
      $file = Get-Item -LiteralPath $path
      if ($file.PSIsContainer -or $file.LinkType -or $file.Length -eq 0 -or $file.Length -gt 64 * 1024) {
        throw 'The agent-authored localization summary must be a non-empty regular Markdown file at most 64 KiB.'
      }
  - name: Upload agent-authored localization summary
    if: always()
    uses: actions/upload-artifact@043fb46d1a93c77aae656e7c1c64a875d1fc6a0a # v7.0.1
    with:
      name: localization-summary
      path: /tmp/gh-aw/agent/localization-summary.md
      if-no-files-found: error
      retention-days: 7
---

## Human-readable summary

After the checks and required review, author
`/tmp/gh-aw/agent/localization-summary.md` yourself using the template below.
The workflow pre-creates an empty file; use the native file edit tool to write
your final Markdown, including when execution is blocked. Do not generate the
prose with a script, render it from checker JSON, or ask another agent to write
it. The workflow publishes your Markdown without composing a summary; the
shared finding-delivery appendix, when present, is not part of the PR comment.
Keep it under 64 KiB and replace every placeholder with observed evidence.

Use `## Localization · Review` for read-only runs or `## Localization · Repair`
when preparing edits. State the outcome and next action in bold. Only report
no action needed after all required checks and the independent review pass.
For incomplete work, lead with the blocker and what must happen next. Describe
repairs as prepared, not pushed; native verification and publication follow.
Use the supplied AI review mode and actual scope, not the native verification
range. Keep the shared actionable findings table visible after coverage when
needed; put supporting evidence in the disclosure and any thread appendix last.

```markdown
## Localization · Review

**<Outcome and next action>**

Coverage: <Full or Delta> — <scope reviewed and any gaps>.
[Workflow run and usage artifacts](https://github.com/${{ github.repository }}/actions/runs/${{ github.run_id }})

<details>
<summary>Localization evidence</summary>

- **Final checks:** <PASS, FIXABLE, BLOCKED, or INVALID_INPUT>
- **Independent review:** <PASS, FIXABLE, BLOCKED, or INVALID_INPUT>

### Scope and findings
<English-source changes reviewed; affected files/locales and key identifiers;
actionable checker findings and human-language findings, distinguished clearly>

### Verification
<Actual checks and their outcomes; independent review verdict or why it
could not run; historical snapshot evidence
must not be described as current-tree validation>

### Changes and limitations
<Localized repairs prepared or why no changes were made;
anything blocked, unverified, or excluded from scope>

</details>
```

Do not quote untrusted resource values or invent counts, check results,
language-quality certification, AI Credits, or token usage. Final billing
telemetry is collected after your execution; link to the run's usage artifacts
instead of guessing those numbers. This summary does not replace running the
actual checks, assessing scope and language quality, or the required safe-output
action.
The Markdown is not a gate. Report `BLOCKED` when a command was denied, failed
to execute, or the independent reviewer did not run; use the native incomplete
outcome instead of requesting a push or acknowledging success.
