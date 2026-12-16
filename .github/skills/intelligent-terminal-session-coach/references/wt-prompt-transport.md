# WT prompt transport

## Resolve the worker in Intelligent Terminal

Use bounded, read-only queries through the agent-owned shell. Before running
even a help command, verify the client belongs to the selected Terminal
installation or an approved development build. Use that absolute executable
path as `$verifiedWtcli` below, never a command found only on `PATH`. If the
client cannot be verified, skip WT queries. Use known, explicit targets.

- **Native pane:** In PowerShell, use
  `& $verifiedWtcli --json get-pane-context -t $paneGuid --max-lines 0 --max-chars 0`
  to corroborate a binding without reading the pane buffer. Metadata alone
  does not establish the worker's conversation or prove progress.
- **ACP helper:** Resolve the actual running host's
  [runtime state directory](../../../../AGENTS.md#runtime-data-and-diagnostics).
  Bind the current helper pane GUID to the live agent instance using trusted
  session or attachment evidence. Use the full history key (provider,
  execution location, ACP `session_id`, and `session_universe` where present)
  for history and receipt reads. Do not guess the history store or fall back
  to a raw session ID when the full identity is unresolved.
  A bounded read of `agent-pane-sessions.jsonl` may locate a candidate, but
  the index can be stale after resume and is not required.
  `& $verifiedWtcli --json pane-status -t $paneGuid` can confirm pane liveness,
  not which conversation it hosts. If the live association cannot be
  verified, report that limitation. Do not substitute the source pane or
  pick the newest session.

Use authorized, conversation-scoped history or artifacts to determine
progress and receipts. Do not read terminal scrollback as a substitute:
the same pane can host another conversation by the time the buffer is read.

## Send only through a session-bound prompt capability

Follow host approvals and the [terminal security model](../../../../doc/security-model.md).
An explicit coaching assignment permits advice, not general terminal input.
Submit only if the host offers a prompt operation that targets the verified
worker conversation, rejects stale or changed input state, and exposes a
verifiable receipt. `wtcli send-keys` does not provide that contract; checking
a composer before a separate keypress does not make it safe. Do not substitute
shell-command insertion, keystrokes, or event publication. Without a suitable
capability, report the limitation and best supported advice in the coach's
own response.

For a supported send, record one pending message with `[source:coach]` and a
unique `[monitor:<receipt>]` tag before submitting. Verify the exact receipt
in the bound conversation. A successful tool exit is not receipt. If receipt
is uncertain, keep the send pending and inspect fresh evidence; do not retry.
