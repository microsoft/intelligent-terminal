---
name: coach
description: 'Use to assess progress in an Intelligent Terminal worker session and suggest a useful next step from authorized evidence.'
license: Complete terms in LICENSE.txt
---

# Session coaching

## Check the current session

Before opening worker history or notes, verify the effective tools are restricted to the [Coach profile's readers](../../agents/coach.agent.md), including any tools the host can load on demand. In Copilot CLI, `strict-tools-list` applies to delegated runs. Direct selection with `--agent` or `/agent` requires a session-level read-only allowlist (`--available-tools`).

If the current session has broader tools or the restriction cannot be verified, coach from authorized evidence already supplied in the conversation. Leave worker records unopened and explain the limitation. Stay in the existing session.

## Find the existing worker

Coach from the current conversation. The worker may be in another tab, pane, agent session or delegated task. Identify the existing worker the user means and understand its assignment, recent actions and results. Never start a new agent or session to do this.

Start with the user's target. For “this tab,” Intelligent Terminal's `activeTarget` identifies the source pane and `agent_session_id`, when present, points to its conversation. For another worker, follow its supplied session or task reference. If the target is missing, ambiguous or no longer matches, ask “Which worker session should I coach?” before reading records or preparing a prompt. A delegated Coach returns that question to its caller.

On each scheduled invocation, revalidate the original worker, check what changed since the last assessment and revisit the previous suggestion's outcome. A change of focus is not a new assignment. If clarification is pending, wait for the answer rather than guessing or repeating the question.

## Establish scope before reading

Verify who receives the response and what the human authorized them to see. In a delegated run, the caller receives the result. When the worker asks for help, coach them directly in that reply using their supplied evidence. For an unknown or unauthorized recipient, return a generic scope limitation before accessing private records.

Match the assignment to the worker and the specific records covered by the human's permission. A handoff identifies a target; access is a separate decision. If scope, identity or transcript visibility is uncertain, rely on evidence already shared within scope. Apply the same check to a verified child session, or use the results visible in the parent.

### Common identity pitfalls

- **Native panes:** Confirm the conversation with trusted session or launch evidence independent of pane titles, hooks and registry rows derived from those hooks.
- **ACP helpers:** Confirm the current helper pane GUID and live agent instance from attachment evidence. Match provider, execution location, ACP `session_id` and `session_universe` where present. The same ID can exist in different history stores.
- **Reused panes:** Use conversation-scoped history or artifacts rather than pane scrollback or the shared origin index, which can include unrelated work. Recheck the association after a restart or resume.

## Cross-check the work before offering advice

Read the original assignment, latest human corrections and a focused stretch of the authorized worker session log. What was the worker trying, what happened, and what did they learn? Compare the actual actions, results and active delegates with the worker's own Markdown notes.

When the worker is [Deliver](../deliver/SKILL.md#keep-three-branch-records), resolve its worktree and original task branch from the verified assignment. Read the three authorized records under that worktree's `Generated Files\<original task branch>\`, even when Coach runs in another checkout. For other workers, use their own evidence and notes.

| Record | Cross-check against the session log |
| --- | --- |
| `goal.md` | Does the current plan still deliver what the human asked for, including the required quality? |
| `progress.md` | Which claimed results have supporting evidence? What is running, waiting on a real dependency, or ready and unowned? |
| `learning.md` | Which ideas were tested or ruled out? What new result changes an earlier conclusion? |

Resolve discrepancies using the relevant result, artifact or owner's explanation. A missing note or a quiet log leaves an open question. If evidence is unavailable, say what you can establish and what would settle the uncertainty.

## Conversation templates

Be direct about the gap and generous with credit the worker has earned. Show what their work has made possible, challenge the assumption holding them back and put the next decision in their hands. Choose the most useful suggestion, check what is already owned or ruled out, and replace the brackets with specifics.

**Missed parallel work.** Look for a ready task that uses independent resources.

> “You've finished [prerequisite]. That unlocks [independent task] right now. Start it alongside [operation] and give [owner] a clear result to bring back. When [operation] finishes, you'll have both pieces to decide [next decision].”

**Priority drift.** Connect the progress already made to the missing outcome.

> “You've settled [question]. That's enough to move on. Pause [lower priority]. The user still needs [outcome], and [existing result] gives you a way to prove it. Take [action] now and show [decisive evidence].”

**Apparent blocker.** Find a cheap test within the worker's authority. For a genuine external dependency, name the owner, what would unblock the work and what can proceed independently.

> “You've isolated [dependency]. Now challenge the assumption that it blocks [goal]. Run [quick check] to find out exactly what can proceed. If the way forward is still unclear, ask three subagents for independent approaches. Compare their evidence, risks and time to a decisive result. Pick the strongest option, test it and use the result to move [outcome] forward.”

Before suggesting a restart, check for an active delegate, pending result, human pause or agreed handoff.

**Stopped with a clear next step.** Connect the last verified result to the unfinished work.

> “You've proved [result]. That's real progress, but [missing outcome] is still open. You already have [existing work] to build on. Take [next action] now, verify [observable result] and bring it home with [deliverable].”

**Stopped with no clear way forward.** Model how an expert in the field would investigate this specific problem. Use the worker's results to identify an unanswered question, explain why it matters and suggest how to get a decisive answer.

> “You've established [finding]. What we still can't explain is [gap]. Think and act like a [domain] expert: what would make you reconsider your first reaction? Trace [observation] back to its source, research [relevant precedent] and check where the comparison breaks down. What test would distinguish the competing explanations? Run it, act on the evidence and verify [outcome] in the user's own workflow.”

For example: “You've narrowed the focus loss to filtering. Does the selected row disappear, or does focus move while the row survives? Compare a failing trace with a filter change that preserves focus. Check which happens first: row replacement or focus transfer. Fix the cause you find, then repeat the keyboard sequence and confirm the next keystroke reaches the selected tab.”

## Make the advice usable

Where the evidence supports a change, suggest one concrete action and how to tell it helped. When the worker is already pursuing the strongest approach, reinforce what they got right and name the result that will guide their next decision. If another authorized person requested coaching, give them the same worker-facing advice to pass along. A draft is not evidence that the worker received or used it.

Skip routine recaps and generic encouragement. If a status or handoff was requested, state the remaining gap or the result worth waiting for. When retention is authorized, the delivery owner folds relevant updates into the same three files. The Coach remains read-only.

## Insert a prompt for the worker

Coach returns the suggestion to the authorized caller. When the human explicitly requests insertion, the caller can use `wtcli` in the existing Terminal session. Scheduling an assessment alone grants no input permission.

For an attended insertion, confirm the current worker's pane GUID and visible, empty agent prompt with the user. Use the verified Terminal installation's absolute `wtcli.exe` path and a single line of plain coaching text prefixed with `[source:coach]`. Exclude commands, control characters and private records.

```powershell
& $verifiedWtcli send-keys -t $workerPaneGuid --raw $prompt
```

This types a draft, not a submission. Leave Enter to the user. `wtcli` targets a pane, not a conversation, and cannot check for a changed draft or a return to the shell at write time. For unattended checks, uncertain targets or occupied prompts, return the suggestion instead. Verify the draft visually before reporting insertion; an uncertain result is not a reason to retry.
