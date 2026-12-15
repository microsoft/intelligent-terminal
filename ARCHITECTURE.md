# Architecture

See [AGENTS.md](./AGENTS.md) for ownership, build and deployment rules.

## Where to start

Native paths below are relative to `src/cascadia/` unless otherwise noted.

| Behavior | Entry points |
| --- | --- |
| Agent pane | In `TerminalApp`, `TabManagement.cpp` pre-warms the helper, `AgentPaneContent.cpp` owns pane chrome and `Tab.cpp` stashes/restores it for `>Toggle AI assistant`. |
| Command palette | `TerminalApp/TerminalPage.cpp` delegates `?<prompt>` through WTA. Bare `?` and the reserved `&<prompt>` are no-ops. |
| Agent orchestration | `TerminalApp/SharedWta.cpp` starts the master. Under `tools/wta/`, see `src/master/mod.rs`, `src/helper/mod.rs` and the [runtime prompt](tools/wta/prompts/terminal-agent.md). |
| Agent selection | [AgentRegistry.h](src/cascadia/inc/AgentRegistry.h) lists Copilot, Claude, Codex, Gemini, OpenCode and Antigravity for ACP and delegation. Pair `custom:<name>` with the matching `acpCustomCommand` or `delegateCustomCommand`. |
| Terminal protocol | Follow [wtcli](src/tools/wtcli/main.cpp) through [IProtocolServer](src/cascadia/TerminalProtocol/TerminalProtocol.idl) and [TerminalProtocolComServer.cpp](src/cascadia/WindowsTerminal/TerminalProtocolComServer.cpp) to [TerminalPage.Protocol.cpp](src/cascadia/TerminalApp/TerminalPage.Protocol.cpp), which dispatches UI work to the UI thread. |
| Windows and remoting | `WindowsTerminal/WindowEmperor.cpp` routes launches and summons windows. `TerminalApp/Remoting.idl` defines the command-line and window request types. |
| Native terminal | `WindowsTerminal` owns the Win32 window, `TerminalApp` manages tabs and panes, `TerminalControl` hosts the XAML control and `TerminalCore` owns UI-independent terminal state. `TerminalConnection` connects to backends such as ConPTY. |
| Settings | `TerminalSettingsEditor` owns the XAML editor. `TerminalSettingsModel` handles [defaults](src/cascadia/TerminalSettingsModel/MTSMSettings.h), inheritance and serialization. |
| Console and shared code | Under `src/`, see `host` for the console host, `winconpty` for ConPTY, `terminal` for VT parsing and adaptation, `buffer` for text storage, `renderer` for rendering and `inc/til.h` and `inc/til/` for TIL utilities. |

## Where to test

- Console: `ut_` directories hold unit tests and `ft_` directories hold
  feature tests, e.g. `src/host/ut_host` and `src/host/ft_host`.
- Terminal: use `ut_app` and `UnitTests_SettingsModel` for unit tests,
  `LocalTests_TerminalApp` for tests requiring TestHostApp and
  `WindowsTerminal_UIATests` for UI Automation. See [TAEF commands](AGENTS.md#native-tests).
- For packaged app scenarios, see [ItE2E](test/e2e/README.md).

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
