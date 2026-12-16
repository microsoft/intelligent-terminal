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

Verify who receives the response and what the human authorized them to see. In a delegated run, the caller receives the result. If the recipient is the worker, unknown or unauthorized, return a generic scope limitation before accessing private records.

Match the assignment to the worker and the specific records covered by the human's permission. A handoff identifies a target; access is a separate decision. If scope, identity or transcript visibility is uncertain, rely on evidence already shared within scope. Apply the same check to a verified child session, or use the results visible in the parent.

### Common identity pitfalls

- **Native panes:** Confirm the conversation with trusted session or launch evidence independent of pane titles, hooks and registry rows derived from those hooks.
- **ACP helpers:** Confirm the current helper pane GUID and live agent instance from attachment evidence. Match provider, execution location, ACP `session_id` and `session_universe` where present. The same ID can exist in different history stores.
- **Reused panes:** Use conversation-scoped history or artifacts rather than pane scrollback or the shared origin index, which can include unrelated work. Recheck the association after a restart or resume.

## Keep the goal across handoffs

For a delivery task, use the authorized [three branch records](../intelligent-terminal-pr-delivery/SKILL.md#keep-three-branch-records) to locate proof. Compare it with the original assignment and current results. A completed subtask can still leave the user's goal open.

The Coach is read-only. Return a compact checkpoint to the authorized recipient: goal, progress since the last check, learning from earlier advice and the next evidence worth checking. When retention is authorized, the delivery owner incorporates relevant updates into the same three files, keeping the goal grounded in the human assignment. On resume, use those records to avoid repeating settled advice.

## Decide what would help

Compare the worker's latest meaningful result with the human's original goal, corrections and the worker's actual role. Read enough recent evidence to see what changed, what the worker learned and which dependency matters next.

**Suggest** a concrete next step when it would change the outcome. Connect the observation to the benefit and the result that would settle the question. For example: “The fix passed locally, but the screenshot came from the previous build. Capturing the same action on the new build would show reviewers what changed.”

**Wait** when the worker or a delegate is already testing the idea. Name the result worth waiting for. On a later check, start from new evidence and retire advice the worker has addressed or disproved.

Keep the response brief and summarize the relevant evidence without quoting private records. State any gap that affects your assessment.
