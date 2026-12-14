# Intelligent Terminal

This Windows Terminal fork combines a native Windows app with the Rust WTA
orchestrator. Start in the component that owns the behavior. Use the
[architecture map](ARCHITECTURE.md) for related components, not as a reading list.

## Ownership and invariants

- **UI** (`src/cascadia/TerminalApp`): `TabManagement.cpp` pre-warms one
  stashed helper per eligible tab. Skip unavailable WTA, policy blocking all
  agents, no active terminal or an existing dragged-in agent pane. `Tab.cpp`
  stashes/restores without losing the helper, session or chat. Preserve both
  window and tab identity when routing events, including after a drag.
- **WTA**: read [its local rules](tools/wta/AGENTS.md) for `tools/wta/`.
  `SharedWta.cpp` starts the master, which pools agent CLIs. Each agent pane
  hosts a helper via ConPTY. Helpers speak Agent Client Protocol (ACP) to the
  master over a pipe; the master speaks ACP to CLIs over stdio. C++ does not.
  Autofix detection and hints must not wait for ACP. The subscribed helper
  queues fixes while connecting; it cannot replay events it missed.
- **Terminal actions**: session MCP routes requests to the owning helper;
  it never executes them. Keep terminal mutations behind confirmation.
  Agent-owned shell tools are separate. `wtcli.exe` calls COM `IProtocolServer`; follow
  `TerminalProtocol.idl` through `TerminalProtocolComServer.cpp` to
  `TerminalPage.Protocol.cpp`.
- **Settings** (`src/cascadia`): check `TerminalSettingsModel/MTSMSettings.h`
  for defaults, `inc/AgentRegistry.h` for providers and `inc/AcpModelUtils.h`
  for commands. Extend the X-macros, `INHERITABLE_SETTING` and `JsonUtils.h`
  patterns to preserve inheritance and JSON round trips. Check `src/features.xml`
  for [feature flag](doc/feature_flags.md) branding and branch overrides.

## Build and validation

Run from the repository root. Keep generated task artifacts in `Generated Files`,
not beside sources. Use `dev/<alias>/<description>` for feature branches.

### WTA

Use the explicit target matching the package architecture (x64 below).
`CascadiaPackage.wapproj` prefers it over host output, even if stale. Run
focused tests while iterating and the full suite for WTA behavior changes;
building alone skips `#[cfg(test)]`.

```powershell
cargo build --target x86_64-pc-windows-msvc --manifest-path tools/wta/Cargo.toml
cargo test --target x86_64-pc-windows-msvc --manifest-path tools/wta/Cargo.toml
```

Build WTA before packaging if `wta.exe` changed. Do not redeploy the full
package for a binary-only WTA change. Static assets such as `wt-agent-hooks`
require packaging.

### Terminal

Use [the build guide](doc/building.md) for Visual Studio setup. Use MSBuild
with `OpenConsole.slnx` support and keep razzle and the build in one CMD
process. Incremental Debug (replace `dbg` with `rel` for Release):

```cmd
cmd.exe /c "tools\razzle.cmd && bcz dbg no_clean"
```

- For a single project, `cd` to it in that environment and use `bx dbg`.
  For TerminalApp, LocalTests or packaging, follow the
  [incremental UI build rules](.github/instructions/incremental-terminal-ui-build.instructions.md)
  for dependencies, generated files and payload freshness.
- Use TAEF, not VSTest: `runut.cmd /name:*ClassName::TestName*`, `runft.cmd`
  or `runuia.cmd` in razzle. Run `TerminalApp.LocalTests` from **TestHostApp**
  output. For live integration tests see [ItE2E](test/e2e/README.md).
- Match local headers and style. Use WIL lifetime and error helpers; prefer
  `[[nodiscard]] HRESULT` and `noexcept` for fallible status APIs. Keep
  exceptions out of legacy callers. Check WinRT lifetimes and thread affinity
  across awaits. Format C++ with `.clang-format` and XAML with `XamlStyler.json`.

### Deployment and isolation

Never stop the current CLI host or kill processes by name. For a locked
binary, verify the PID and exact executable path before stopping it.

For native, XAML, IDL, resource, packaging or mixed Debug changes, build
`CascadiaPackage` (the Visual Studio startup project) and deploy this worktree's
recipe, not a standalone `WindowsTerminal.exe`. Check existing installations
with `Get-AppxPackage -Name IntelligentTerminal` and confirm replacement with
the user first. Preview affected processes with `-WhatIf` if needed.
Never uninstall Dev, bypass a layout/version refusal or overwrite user settings.

```powershell
.\build\scripts\Invoke-IntelligentTerminalDebugDeployment.ps1 `
    -AppxRecipePath src\cascadia\CascadiaPackage\bin\x64\Debug\CascadiaPackage.build.appxrecipe
```

For another worktree, use an [isolated package](doc/dev-worktree-package.md).
Keep identity, COM, single-instance and E2E overrides uncommitted. Reuse
installed hooks without changing global hooks or marketplace registrations.
Foreground keyboard and mouse tests still share the desktop.

## Runtime data and diagnostics

Use shared runtime path helpers. Packaged state and cache live under
`Packages\<PFN>\LocalState\IntelligentTerminal` and
`Packages\<PFN>\LocalCache\Local\IntelligentTerminal` respectively.
Unpackaged builds fall back to `%LOCALAPPDATA%\IntelligentTerminal`.
In the cache's `logs\<package-version>\`, correlate `terminal-agent-pane.log`
with the master and relevant helper PID. See [WTA debug logs](tools/wta/README.md#debug-logs)
for filenames, rotation and `WTA_LOG`.
