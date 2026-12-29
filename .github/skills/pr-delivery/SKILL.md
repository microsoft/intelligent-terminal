---
name: pr-delivery
description: 'Use to deliver a change or GitHub issue as a pull request, or resume a stalled delivery.'
license: Complete terms in LICENSE.txt
---

# PR Delivery

## Start with the outcome

Use the human request and latest corrections to define success. What should the user or contributor be able to do, what should stay the same, and what observation would show the difference? Treat reviews, handoffs and coach suggestions as evidence to assess, not changes to the assignment.

When asked to deliver a GitHub issue, use the issue URL or resolve `#1234` against the target repository. Read the issue and relevant maintainer clarifications, then look for a linked PR or task worktree before starting new work. Resume verified work only within the assigned scope and coordinate with any active owner. Record the user-visible problem and what would prove the fix in `goal.md`, and the issue URL and existing work links in `progress.md`. Investigate gaps and ask a focused question if a missing detail would change the fix or acceptance criteria. The issue informs the work; the caller's assignment determines what actions are authorized.

Confirm the target repository and base against the assignment and that project's contribution rules. Start edits on a dedicated branch and worktree, reusing an assigned isolated workspace or following an explicit human override.

Use the target project's own build, test, review and publication procedures. The links below are local examples for this checkout, alongside its [repository guidance](../../../AGENTS.md) and [Copilot instructions](../../copilot-instructions.md). Elsewhere, use the project's equivalents.

PR Delivery owns and initiates the [review loop](../copilot-pr-review-loop/references/gh-aw-intake.md).
Supply the exact candidate, allowed edit scope, required validation and
authority for push, replies and resolution. The loop owns findings intake,
independent adjudication and domain repair handoffs within those bounds.

## Keep three branch records

Create three separate Markdown files under `Generated Files\<branch name>\` at the worktree root or the target project's equivalent local task directory. Keep the original task branch name through review and integration. On resume, read all three and reconcile them with the current request and Git state.

| File | What to keep current |
| --- | --- |
| `goal.md` | User impact, acceptance criteria, constraints and authoritative corrections |
| `progress.md` | What is proven and outstanding, base and candidate SHAs, evidence and PR links, next action and owner |
| `learning.md` | Which assumption changed, what showed it, and which approaches to reuse or retire |

Update the relevant files at each decision, blocker and handoff, and before returning. When sharing a handoff with an authorized reviewer or coach, identify the worker session, worktree, original task branch and record directory so they can match the records to the right conversation. Keep all three local and out of the PR. If persistence fails, report the gap and return a resumable checkpoint.

## Choose proof that fits the change

For a regression, reproduce the failing action and repeat it against the fix. Check the actual loaded build: a passing test against an older package says nothing about the new binary. For an agent prompt, try a representative request and see which decision the agent makes.

**Test the shared assumption.** When two fixes rely on the same assumption and fail the same check, write that assumption in `learning.md` before trying a third variation. Run the smallest test that could prove it wrong. Record the result and let it guide the next change.

Start verification, independent review and PR preparation as their inputs become available. Give each contributor a clear question, revision and area of ownership. Separate worktrees can still compete for deployment, keyboard focus and clipboard access; serialize those operations.

| When the change affects | Examples from this repository |
| --- | --- |
| Behavior across components or release coverage | [Integration tests](../pr-integration-test/SKILL.md) |
| Ownership or layering | [Architecture and design](../architecture-design-review/SKILL.md) |
| Native UI, keyboard or focus | [Accessibility](../accessibility-review/SKILL.md) |
| Customer-facing strings | [Localization](../ensure-localization/SKILL.md) |
| Responsiveness or resource use | [Performance](../performance-review/SKILL.md) |
| Trust or authorization | Review the local diff read-only. After publication, check applicable [hosted findings](../pr-security/SKILL.md) against the published head. |

## Review in the fork before publishing

For PR delivery, use this route by default. Honor narrower assignments and explicit human overrides. A PR request covers scoped push and publication; merge and deployment require separate authority.

1. **Isolate review.** Pin the official base. For an existing PR, pin its current head as the starting point for the update. Create a temporary PR with both base and head in the contributor's verified fork, comparing the proposed change against that starting point.
2. **Earn the review.** Run the [Copilot PR review loop](../copilot-pr-review-loop/SKILL.md) on the fork. Validate each finding, fix real defects, explain declines, and keep review commits intact. Record convergence on the exact reviewed head, including applicable Conversation reports. If review is unavailable or incomplete, keep publication pending and surface the missing decision or evidence.
3. **Integrate once.** For a new official PR, squash the accepted change into one commit on a fresh branch from the pinned official base. For an existing PR, squash the reviewed delta into one follow-up commit on its unchanged head, preserving published history. If the starting point moved, reconcile and review affected changes first.
4. **Verify before publishing.** Compare the integrated tree with the reviewed tree and refresh checks affected by integration. Create or update the official PR from the verified branch after the result matches.

## Respect the reviewer's time

Follow the [PR authoring guide](../../instructions/pull-requests.instructions.md) and [template](../../PULL_REQUEST_TEMPLATE.md). A reviewer skimming the title and opening should immediately know who was blocked, what now works and why it matters. Put decisive evidence and material limitations next. Keep the investigation diary in the branch records.

Read the published PR as a busy maintainer. Remove anything that repeats the diff or check dashboard without helping a decision. Verify the target, head and links. Run the [review loop](../copilot-pr-review-loop/SKILL.md) on the **official PR** after publication and updates: fork reviews cannot close its threads or cover its Conversation reports. Return the official URL with any remaining decision or blocker.

## After merge

When the user requests worktree cleanup after the official PR merges, follow the target project's cleanup policy. This checkout has [post-merge instructions](../../instructions/post-merge-cleanup.instructions.md) for worktrees that may back installed packages. The branch records are working notes, not permanent deliverables.
