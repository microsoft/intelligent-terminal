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
  Include a compact table with one row per changed file, relevant line ranges
  or links to the PR diff, what changed, and why that change is necessary.
  Group generated-only files when they share a rationale. Do not require commit
  hashes or revision-history bookkeeping in the description.
- Keep comments focused on the finding, decision, or new evidence. When updating
  a PR, reconcile stale claims and preserve meaningful public behavioral facts.

Example table shape (replace the placeholders with the actual change):

| File / changed lines | Change | Why necessary |
| --- | --- | --- |
| `src/cascadia/TerminalApp/Tab.cpp` — relevant lines or PR diff link | Preserve the stashed agent pane on restore. | Keep chat history when toggling the assistant. |

## Choose evidence for the change

- For visible UI appearance or interaction changes, include genuine annotated
  before/after screenshots. Label Before and After, mark the relevant area, and
  describe the scenario; keep conditions comparable. Do not fabricate captures
  or edit product pixels to simulate the result.
- Add a short video alongside the screenshots when interaction, timing, or motion
  is needed to understand the change. Show the relevant action and result.
- For architecture changes, include before/after architecture diagrams showing
  the affected components, boundaries, and interactions. Explain what changes
  and why; match both diagrams to the actual design.
- For changes that do not alter architecture, add a diagram only when it helps
  explain the change. Do not manufacture a structural change.
- Do not require screenshots, video, architecture diagrams, or application builds
  for documentation-only changes that do not need them. If applicable evidence
  cannot be captured, disclose the gap rather than presenting it as verified.

## Include only change-specific validation information

- Run the repository's normal checks for the changed area. Do not fill the PR
  with routine build, test, lint, CI, or review-status reports, success counts,
  toolchain inventories, or command transcripts, even in collapsed details.
- Under the template's validation heading, describe only additional setup or
  validation steps this PR requires beyond the normal workflow, and any
  change-specific behavioral evidence that helps assess the result. Include
  commands only when needed for those additional steps.
- If no additional steps are needed, say so briefly. Do not invent extra work
  or require application builds and client exercises for instruction-only edits.
- Disclose material failures, missing required evidence, and compatibility
  limitations that affect the review decision. Do not hide them as routine
  output or claim unobserved behavior.

Prefer “Toggling the assistant preserves the conversation” over “All build and
test commands passed,” and report the behavior only when actually observed.
