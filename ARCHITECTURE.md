# Architecture

See [AGENTS.md](./AGENTS.md) for ownership, build and deployment rules.

## Where to start

| Behavior | Entry points |
| --- | --- |
| Agent pane | In `src/cascadia/TerminalApp`, `TabManagement.cpp` pre-warms the helper, `AgentPaneContent.cpp` owns pane chrome and `Tab.cpp` stashes/restores it for `>Toggle AI assistant`. |
| Command palette | `TerminalPage.cpp` delegates `?<prompt>` through WTA. Bare `?` and the reserved `&<prompt>` are no-ops. |
| Agent orchestration | `SharedWta.cpp` starts the master. Under `tools/wta/`, see `src/master/mod.rs`, `src/helper/mod.rs` and the [runtime prompt](tools/wta/prompts/terminal-agent.md). |
| Native terminal | Under `src/cascadia/`, `WindowsTerminal` owns the Win32 window, `TerminalApp` manages tabs and panes, `TerminalControl` hosts the XAML control and `TerminalCore` owns UI-independent terminal state. |
| Console and shared code | Under `src/`, see `host` for the console host, `winconpty` for ConPTY, `terminal` for VT parsing and adaptation, `buffer` for text storage and `renderer` for rendering. |

## Design references

- [`doc/specs/Multi-window-agent-pane.md`](./doc/specs/Multi-window-agent-pane.md)
  — authoritative spec for the per-tab + per-window agent pane routing model
  (helper-per-tab, stash/restore, cross-window drag, owner-lock).
- [`tools/wta/OVERVIEW.md`](./tools/wta/OVERVIEW.md) — WTA crate overview.
- [`doc/specs/`](./doc/specs/) — feature-level specs (agent OOBE, agent
  failure handling, connection resilience, LLM agent event integration, …).
- [`doc/wtcli-commands.md`](./doc/wtcli-commands.md) — `wtcli` reference.
- [Session tracking](doc/specs/hybrid-agent-session-tracking.md), [security boundaries](doc/security-model.md),
  [WTA customization](tools/wta/CUSTOMIZATION.md) and [installer builds](doc/building-installer.md).

Inherited Windows Terminal / OpenConsole architecture documents live under
[`doc/`](./doc/) ([code organization](doc/ORGANIZATION.md), terminal-v2-roadmap.md, the process model
spec, etc.). Those describe the underlying Windows Terminal codebase that
Intelligent Terminal forks from.
