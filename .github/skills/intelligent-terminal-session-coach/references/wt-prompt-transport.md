# WT prompt transport

## Resolve the worker in Intelligent Terminal

Use trusted metadata and authorized session history or artifacts already
available to the coach. Do not launch a client or a Terminal server to look
for an absent binding. The coach has no general shell access; `wtcli` pane
queries can activate a replacement server and are not an observation fallback.

- **Native pane:** Treat pane metadata and hook-derived associations as
  lookup hints, not proof of the worker's conversation. Before reading
  history, corroborate the association with independent, trusted session
  or launch evidence. A registry row derived from the same hook is not
  independent evidence.
- **ACP helper:** Bind the current helper pane GUID to the live agent instance
  using trusted session or attachment evidence. Use the full history key (provider,
  execution location, ACP `session_id`, and `session_universe` where present)
  for history and receipt reads. Do not guess the history store or fall back
  to a raw session ID when the full identity is unresolved.
  Do not read the shared origin index to locate a worker: it can contain
  unrelated sessions and can be stale after resume. Pane liveness
  does not establish which conversation it hosts. If the live association
  cannot be verified, report that limitation. Do not substitute the source
  pane or pick the newest session.

Use authorized, conversation-scoped history or artifacts to determine
progress and receipts. Do not read terminal scrollback as a substitute:
the same pane can host another conversation by the time the buffer is read.

## Send only through a session-bound prompt capability

Follow host approvals and the [terminal security model](../../../../doc/security-model.md).
An explicit coaching assignment permits advice, not general terminal input.
The shared profile is observation-only. Before enabling delivery in a host,
allowlist a prompt operation that targets the verified worker conversation,
rejects stale or changed input state, and exposes a verifiable receipt.
`wtcli send-keys` does not provide that contract; checking
a composer before a separate keypress does not make it safe. Do not substitute
shell-command insertion, keystrokes, or event publication. Without a suitable
capability, report the limitation and best supported advice in the coach's
own response.

For a supported send, record one pending message with `[source:coach]` and a
unique `[monitor:<receipt>]` tag before submitting. Verify the exact receipt
in the bound conversation. A successful tool exit is not receipt. If receipt
is uncertain, keep the send pending and inspect fresh evidence; do not retry.
