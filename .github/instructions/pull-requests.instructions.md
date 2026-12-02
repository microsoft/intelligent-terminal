---
description: 'Create or update Intelligent Terminal pull requests with a concise reviewer story and relevant, truthful evidence.'
applyTo: '.github/instructions/pull-requests.instructions.md'
---

# Pull request authoring

Follow this contract when creating or updating an Intelligent Terminal PR title,
body, comment, or supporting evidence. The file glob covers maintenance of this
contract; the task trigger in [the root instructions](../copilot-instructions.md)
requires reading it for PR work, not unrelated code changes.

## Tell the reviewer what matters

- Use a specific title describing the outcome, not the work session.
- Lead with the user problem, the fix, and the benefit. For repository-only
  changes, identify the affected contributor workflow instead of inventing an
  application impact.
- Read the [current PR template](../PULL_REQUEST_TEMPLATE.md) before drafting or
  revising the body. Preserve its headings and checklist items; explain
  inapplicable items without claiming they passed.
- Put the change explanation under the template's detailed-description heading.
  Include a compact table with one row per changed file, changed-line links,
  what changed, and why that file's change is necessary. Group generated-only
  files when they share a rationale.
- Pin source links to full commit SHAs in `microsoft/intelligent-terminal`.
  Link additions and modifications to changed lines at the PR head, and deletions
  to lines at the base. Refresh affected links after pushing revisions.
- Keep comments focused on the finding, decision, or new evidence. When updating
  a PR, reconcile stale claims and preserve meaningful public behavioral facts.

Example table shape (replace the placeholders with real pinned line links):

| File / changed lines | Change | Why necessary |
| --- | --- | --- |
| `src/cascadia/TerminalApp/Tab.cpp` — head lines | Preserve the stashed agent pane on restore. | Keep chat history when toggling the assistant. |

## Choose evidence for the change

- For visible UI appearance or interaction changes, include genuine annotated
  before/after screenshots. Label the relevant area and identify the compared
  revisions and scenario; keep conditions comparable. Do not fabricate captures
  or edit product pixels to simulate the result.
- Add a short video alongside the screenshots when interaction, timing, or motion
  is needed to understand the change. Show the relevant action and result.
- Add source-backed architecture evidence only when it clarifies affected
  boundaries, ownership, or interactions. Do not manufacture a structural change.
- Do not require screenshots, video, architecture diagrams, or application builds
  for documentation-only changes that do not need them. If applicable evidence
  cannot be captured, disclose the gap rather than presenting it as verified.

## Summarize verification honestly

- Under the template's validation heading, state the scenarios checked, observed
  outcomes, and relevant limitations for the current candidate. Distinguish
  passed, failed, and not-run checks; do not hide material failures in details.
- Follow existing repository validation requirements for the changed area. Keep
  required commands and their results reproducible in collapsed `<details>` or
  linked CI evidence, not as the main story. Include environment details only
  when they affect interpretation or reproduction; omit local disk bookkeeping.
- For documentation-only PRs, use relevant Markdown, frontmatter, link, and
  example checks. State when instruction behavior was not exercised in a client.

Prefer “Toggling the assistant preserves the conversation; closing and reopening
the tab starts a new session” over “Ran build and test commands.” Report those
outcomes only when actually observed.
