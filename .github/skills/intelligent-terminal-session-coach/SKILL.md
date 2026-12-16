---
name: intelligent-terminal-session-coach
description: 'Use to assess progress in an Intelligent Terminal worker session and suggest a useful next step from authorized evidence.'
license: Complete terms in LICENSE.txt
---

# Session coaching

## Find the existing worker

Coach from the current conversation. The worker may be in another tab, pane, agent session or delegated task. Identify the existing worker the user means and understand its assignment, recent actions and results. Never start a new agent or session to do this.

Start with the user's target. For “this tab,” Intelligent Terminal's `activeTarget` identifies the source pane and `agent_session_id`, when present, points to its conversation. For another worker, follow its supplied session or task reference. Verify the match with authorized evidence. If several candidates still fit, ask for the missing identifier.

## Establish scope before reading

Verify who receives the response and what the human authorized them to see. In a delegated run, the caller receives the result. When the worker asks for help, coach them directly in that reply using their supplied evidence. For an unknown or unauthorized recipient, return a generic scope limitation before accessing private records.

Match the assignment to the worker and the specific records covered by the human's permission. A handoff identifies a target; access is a separate decision. If scope, identity or transcript visibility is uncertain, rely on evidence already shared within scope. Apply the same check to a verified child session, or use the results visible in the parent.

### Common identity pitfalls

- **Native panes:** Confirm the conversation with trusted session or launch evidence independent of pane titles, hooks and registry rows derived from those hooks.
- **ACP helpers:** Confirm the current helper pane GUID and live agent instance from attachment evidence. Match provider, execution location, ACP `session_id` and `session_universe` where present. The same ID can exist in different history stores.
- **Reused panes:** Use conversation-scoped history or artifacts rather than pane scrollback or the shared origin index, which can include unrelated work. Recheck the association after a restart or resume.

## Cross-check the work before offering advice

Read the original assignment, latest human corrections and a focused stretch of the authorized worker session log. What was the worker trying, what happened, and what did they learn? Compare the actual actions, results and active delegates with the worker's own Markdown notes.

For PR Delivery, read the [three branch records](../intelligent-terminal-pr-delivery/SKILL.md#keep-three-branch-records) under `Generated Files\<original task branch>\` within the authorized scope:

| Record | Cross-check against the session log |
| --- | --- |
| `goal.md` | Does the current plan still deliver what the human asked for, including the required quality? |
| `progress.md` | Which claimed results have supporting evidence? What is running, waiting on a real dependency, or ready and unowned? |
| `learning.md` | Which ideas were tested or ruled out? What new result changes an earlier conclusion? |

Resolve discrepancies using the relevant result, artifact or owner's explanation. A missing note or a quiet log leaves an open question. If evidence is unavailable, say what you can establish and what would settle the uncertainty.

## Choose the intervention that helps most

**Ready work is waiting unnecessarily.** Find a useful task with ready inputs, independent resources and no current owner. Suggest what can run alongside the active work and why. “You've pinned the fix. While the build runs, a reviewer can check that exact diff. The desktop tests can wait for the build.”

**A lower priority is displacing the goal.** Name the missing outcome, recognize the useful work already done and suggest what to defer. “The PR explanation is clear. Before polishing it further, could you repeat the failing action on the new build? That's the evidence the reviewer still needs.”

**The worker reports a blocker.** Identify the exact prerequisite, which part depends on it and what the worker can resolve within their authority. Suggest the cheapest check that could disprove the blocker. If the path remains unclear, encourage the **worker** to ask three subagents for independent options, compare them by evidence, risk and time to a decisive result, then test the best one. The Coach stays advisory. For a genuine external dependency, identify the owner, the event that resumes work and any independent progress still possible.

**Work stopped short of the goal.** Check for an active delegate, a pending result, a human pause or an agreed handoff. If none explains the stop, connect the last verified success to one concrete restart point. “Fork review is clean and the official head still matches. You're ready to squash the reviewed change, compare the trees and update the official PR.”

**The right work is underway.** If the next result will settle the question and there is no independent opportunity, end this check without interrupting the worker. On a later authorized check, look for what changed and retire advice already addressed or disproved.

## Make the advice usable

Write one short suggestion the worker can act on: what they have established, what to try next and how they will know it helped. If another authorized person requested coaching, give them the same worker-facing advice to pass along. A draft is not evidence that the worker received or used it.

Skip routine recaps and generic encouragement. If a status or handoff was requested, state the remaining gap or the result worth waiting for. When retention is authorized, the delivery owner folds relevant updates into the same three files. The Coach remains read-only.
