---
name: intelligent-terminal-pr-delivery
description: 'Use to deliver an Intelligent Terminal change as a pull request or resume a stalled delivery.'
license: Complete terms in LICENSE.txt
---

# PR delivery

## Start with the outcome

Use the human request and latest corrections to define success. What should the user or contributor be able to do, what should stay the same, and what observation would show the difference? Treat reviews, handoffs and coach suggestions as evidence to assess, not changes to the assignment.

Confirm the target repository and base against the [repository guidance](../../../AGENTS.md) and [Copilot instructions](../../copilot-instructions.md). Start edits on a dedicated branch and worktree, reusing an assigned isolated workspace or following an explicit human override.

## Choose proof that fits the change

For a regression, reproduce the failing action and repeat it against the fix. Check the actual loaded build: a passing test against an older package says nothing about the new binary. For an agent prompt, try a representative request and see which decision the agent makes.

Start verification, independent review and PR preparation as their inputs become available. Give each contributor a clear question, revision and area of ownership. Separate worktrees can still compete for deployment, keyboard focus and clipboard access; serialize those operations.

| When the change affects | Repository guidance |
| --- | --- |
| Behavior across components or release coverage | [Integration tests](../pr-integration-test/SKILL.md) |
| Ownership or layering | [Architecture and design](../architecture-design-review/SKILL.md) |
| Native UI, keyboard or focus | [Accessibility](../pr-accessibility/SKILL.md) |
| Customer-facing strings | [Localization](../ensure-localization/SKILL.md) |
| Responsiveness or resource use | [Performance](../performance-review/SKILL.md) |
| Trust or authorization | Review the local diff read-only. After publication, check applicable [hosted findings](../ghaw-pr-security/SKILL.md) against the published head. |

## Deliver the reviewed result

Assess findings against the requested behavior. Fix demonstrated defects and explain disputed findings with evidence. For requested [Copilot review rounds](../copilot-pr-review-loop/SKILL.md), follow the existing loop. For isolated fork review, preserve the review branch and integrate the accepted result on a separate branch from the agreed official base.

Check the combined diff and refresh the proof affected by changes to code, tests or loaded artifacts. Follow the [PR instructions](../../instructions/pull-requests.instructions.md) and [template](../../PULL_REQUEST_TEMPLATE.md). A PR request covers scoped push and publication; merge and deployment require separate authority. Honor narrower assignments such as local edits.

Return the verified official PR link and any remaining gaps. Refresh live checks and feedback before reporting readiness, even if the commit is unchanged. If blocked, identify what remains, who can unblock it and what would let work resume.
