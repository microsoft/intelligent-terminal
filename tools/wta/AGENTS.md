# WTA development

These rules apply to `tools/wta/`. Paths under `src/` below are crate-relative
unless marked as repository paths. See [the root guide](../../AGENTS.md#wta)
for Cargo commands, packaging and process safety.

## Roles and ownership

WTA is a Rust binary with three launch modes:

- **Master** (`--master <pipe>`, `src/master/mod.rs`): multiplexes helpers
  over pooled CLI processes. Use [agent_key](src/agent_lifecycle.rs) to
  preserve agent identity, execution source, command, provider binding and
  model lifecycle. Installed, policy-allowed native host agents other than
  Gemini and Antigravity initialize in the background at
  startup and remain resident. Gemini and Antigravity are excluded from automatic
  sidebar discovery; explicit selections initialize on demand.
- **Helper** (`--connect-master <pipe>`, `src/helper/mod.rs`, `src/app.rs`):
  one ratatui UI per pane. Owns pane-local state and `ShellManager`.
- **CLI command** (`src/cli/`): one-shot commands such as `delegate` and `sessions`.

Bare `wta` without a role flag or subcommand is invalid. The session MCP
listener is a master-owned service, not a fourth launch mode.

## Protocol boundaries

### ACP

Master is the ACP client of the CLI and the ACP agent for helpers. Route
permissions and `terminal/*` requests through `session_to_helper` to the
owning helper. `ShellManager` owns ACP client terminals. Ordinary tool calls
reported by the agent are display-only; do not add process controls for them.

### Session MCP

Master owns one loopback Streamable HTTP listener and publishes an independent
server name and bearer capability for each eligible ACP session. WSL sessions
use an on-demand distro-local relay to that listener. The endpoint exposes:

- `run_command_in_current_shell`
- `create_workspace`
- `delegate_task_in_new_workspace`
- `request_user_input`

Treat the bearer capability as the session identity. Revoke it when the exact
agent CLI instance exits. Route requests through `session_to_helper`; the MCP
endpoint must not execute terminal actions.

### WT protocol

All Windows Terminal operations use `CliChannel`, which invokes `wtcli.exe`;
`wtcli` activates the COM `IProtocolServer` discovered through `WT_COM_CLSID`.

Follow `src/shell/wt_channel/cli_channel.rs` into the repository's
[CLI client](../../src/tools/wtcli/main.cpp),
[IDL](../../src/cascadia/TerminalProtocol/TerminalProtocol.idl) and
[COM server](../../src/cascadia/WindowsTerminal/TerminalProtocolComServer.cpp).

Do not treat `WT_COM_CLSID`, `pipe-id`, or `set-env` as security boundaries.
The human-facing WTA CLI intentionally does not expose direct keystroke
injection; internal `ShellManager::wt_send_input` uses `wtcli send-keys`.

## Agent commands

The Terminal settings layer resolves built-in IDs to ACP command lines.
[AcpModelUtils.h](../../src/cascadia/inc/AcpModelUtils.h) is authoritative for those commands and
adapter versions; do not copy them into WTA code or documentation.

Custom agents arrive as a resolved `--agent` command plus their canonical
`custom:<name>` ID. Do not re-parse a known ID from an adapter command when the
host supplied `--agent-id`.

Custom ACP history discovery reads the master's own host channel through
`wtcli get-settings --custom-acp-commands`. This local projection uses the
existing raw settings read and current custom-agent policy; ordinary
`get-settings` is unchanged. An independent bounded five-second refresh retains
the last valid catalog on failure and reports a sanitized discovery error.
Catalog commands never come from helpers or events. Catalog-only edits do not
restart helpers or the master, retire pooled clients, or alter live session
routes. Superseded catalog generations cannot commit history or native inference.
An exact custom selection from trusted master startup argv remains eligible for
history when no catalog binding exists; it never becomes a discovery entry.
A current catalog binding takes precedence for shared history.

## State and routing invariants

- Preserve both window and tab identity. For registry lookups and reductions,
  keep the qualified `SessionIdentity` when available. Raw session IDs can
  collide across providers, locations and session universes.
- Helper disconnect, agent exit, pane close, and master restart are distinct
  lifecycle events; do not collapse them into one generic failure.
- Command resolution must preserve the active pane's cwd, host PATH, shell,
  and PowerShell profile behavior. Return `exists`, `not_found`,
  `indeterminate`, or `unsupported` precisely.

## Session management

The registry models activity and liveness separately:

- Activity: `Idle`, `Working`, `Attention`, or `Error`
- Liveness: `Live`, `Ended`, or `Historical`

Agent-pane and shell-pane sessions have different focus/resume behavior.
Keep routing decisions in the pure `session_mgmt::decide_enter_action`
boundary and side effects in its dispatch callers.

The picker currently defaults to shell-pane sessions through
`MVP_SESSIONS_ORIGIN_FILTER`; `WTA_SESSIONS_SHOW_AGENT_PANE=1` is the debug
override. Do not change that product behavior incidentally.

See [tracking](../../doc/specs/hybrid-agent-session-tracking.md),
[history filtering](../../doc/specs/per-cli-history-filtering.md) and
[WSL resume](../../doc/specs/wsl-session-management.md) for details.

## Dependencies and generated notices

Keep code compatible with the [CI toolchain pin](rust-toolchain.toml) and
Windows static CRT. Change the pin only for an explicit toolchain update.
CI uses MSRustup; repo-root local commands use the installed active toolchain.

When `Cargo.toml`, Cargo features, or `Cargo.lock` changes the shipped
dependency graph, regenerate and commit both `tools/wta/cgmanifest.json` and the
generated WTA block in `/NOTICE.md`:

```powershell
$env:RUSTUP_TOOLCHAIN = 'stable'
pwsh -File .\build\scripts\Generate-WtaThirdPartyNotices.ps1
```

The generator requires PowerShell 7+. Generated artifacts are not edited by
hand.

## Rust changes

Follow the [Rust](../../.github/instructions/rust.instructions.md) and
[WTA](../../.github/instructions/rust-wta.instructions.md) rules for runtime
paths, logging, localization and tests. See [README.md](README.md) for CLI
usage and diagnostics.
