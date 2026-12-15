# Intelligent Terminal

This Windows Terminal fork builds the native app with MSBuild and the Rust
agent orchestrator (WTA) with Cargo. Run the examples from the repository
root in PowerShell on Windows x64. Use `dev/<alias>/<description>` branches.
Put task logs, screenshots and scratch reports under `.\Generated Files\`;
leave build outputs in their normal locations.

## Build and validation

| Change | Build and verify |
| --- | --- |
| First build or mixed Rust/native | Build WTA first, then Terminal. Test both affected areas. |
| WTA only | Run Cargo tests; build `wta.exe` for live use. No full redeployment for a binary-only change. |
| Native only | Reuse current WTA. Build the affected solution target and run focused TAEF tests. Deploy for app changes. |
| Product UI, resources, packaging or static assets such as `wt-agent-hooks` | Build and deploy the package; verify the changed behavior in the installed app. |
| Documentation only | Check changed commands, links and instruction scopes. No app build. |

### WTA

Use the active Rust toolchain from the repo root, not `tools/wta/`.
Never mix host and explicit targets: packaging prefers explicit output even
if stale. Use `aarch64-pc-windows-msvc` for ARM64 packages and `--release`
for Release builds.

```powershell
cargo build --target x86_64-pc-windows-msvc --manifest-path tools/wta/Cargo.toml
cargo test --target x86_64-pc-windows-msvc --manifest-path tools/wta/Cargo.toml
```

Append a test-name filter while iterating; run unfiltered for behavior changes.
Build alone skips `#[cfg(test)]`. Check formatting with
`cargo fmt --manifest-path tools/wta/Cargo.toml --check`. Debug output:
`tools\wta\target\x86_64-pc-windows-msvc\debug\wta.exe`. For WTA edits
follow [crate rules](tools/wta/AGENTS.md), including dependency notices.

### Terminal

Use Visual Studio (prefer 2026) with [the repo workloads](.vsconfig) and
MSBuild with `.slnx` support. Keep `razzle.cmd` and the build in one CMD
process. In a native ARM64 shell, razzle defaults to x86. To build **x64
on ARM64**, put x64 MSBuild first on PATH before razzle, then use the
explicit `/p:Platform=x64` command below. The platform alone can still
select an x86 librarian and fail with `LNK1112`.

```powershell
$msbuild = & "${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer\vswhere.exe" -latest -prerelease -products '*' -requires Microsoft.Component.MSBuild -find 'MSBuild\Current\Bin\amd64\MSBuild.exe' | Select-Object -First 1
if (!$msbuild) { throw 'x64 MSBuild not found' }
$env:PATH = "$(Split-Path $msbuild);$env:PATH"
```

```powershell
# Full solution in an x64 shell. Use rel for Release. Bare bcz cleans first.
cmd.exe /d /c "tools\razzle.cmd && bcz dbg no_clean"

# One solution target with dependencies, here the Debug package recipe.
cmd.exe /d /c "tools\razzle.cmd && msbuild OpenConsole.slnx /m /p:Configuration=Debug /p:Platform=x64 /p:GenerateAppxPackageOnBuild=false /p:AppxBundle=Never /t:Terminal\CascadiaPackage"
```

Replace the `/t:` value with `Build` for the full solution,
`Terminal\TerminalApp` for the app DLL,
`Terminal\Tests\TestHostApp` for LocalTests and their host, or
`Terminal\Tests\SettingsModel_UnitTests` for SettingsModel. Prefer solution
targets on a cold checkout: direct project builds can miss generated headers
and WinRT metadata.

In a razzle CMD, `bz dbg` is short for `bcz dbg no_clean`. In a project
directory, `bx dbg` builds its solution target and `bcx dbg` rebuilds it.
Use `audit` instead of `dbg` for [AuditMode static analysis](doc/building.md#configuration-types).
For warm UI builds follow the
[incremental build rules](.github/instructions/incremental-terminal-ui-build.instructions.md).

### Native tests

Use TAEF, not VSTest. After building the relevant target, replace the example
filter with the regression under test. Append `/list` to check discovery
without running; zero matches are not a pass. If only TestHost was built
and `..\TE.exe` is absent, use `%TAEF%` in an x64 razzle CMD.

```powershell
# TerminalApp.LocalTests runs from TestHostApp, not LocalTests_TerminalApp.
cmd.exe /d /c "cd bin\x64\Debug\TestHostApp && ..\TE.exe TerminalApp.LocalTests.dll /name:*TabTests::EnsureTestsActivate*"

# SettingsModel needs its own TE.exe beside resources.pri.
cmd.exe /d /c "cd bin\x64\Debug\UnitTests_SettingsModel && .\TE.exe SettingsModel.Unit.Tests.dll /name:*ColorSchemeTests::ParseSimpleColorScheme*"

# Entire unit suite after a full Debug build, in a fresh x64 shell.
cmd.exe /d /c 'tools\razzle.cmd && set "_LAST_BUILD_CONF=Debug" && runut.cmd'
```

To [debug one test](doc/TAEF.md#debugging-tests), append `/waitForDebugger`
after its `/name:` filter and attach to the PID TAEF prints. Omit `/list`.

`razzle.cmd` alone does not set `_LAST_BUILD_CONF`. Use the same wrapper
with `runft.cmd` for console feature tests or `runuia.cmd` for Debug console
UI automation (starts WinAppDriver). Neither validates the packaged Terminal UI.

### Deployment and isolation

Never stop the current CLI host or kill processes by name. For a locked
binary, stop only a PID whose executable path exactly matches the output.

For native, XAML, IDL, resource, packaging or mixed Debug changes, deploy this
worktree's `CascadiaPackage` recipe, not a standalone `WindowsTerminal.exe`.
Check `Get-AppxPackage -Name IntelligentTerminal` **before** deployment. Stop
if a same-name package has a different family or belongs to another layout.
The script checks only `IntelligentTerminal_rd9vj3e6a2mbr`; even `-WhatIf`
can report "not currently installed" for a different publisher. Preview
process closures and confirm replacement with the user first. Never uninstall
Dev, bypass a layout/version refusal or overwrite settings.

```powershell
.\build\scripts\Invoke-IntelligentTerminalDebugDeployment.ps1 `
    -AppxRecipePath src\cascadia\CascadiaPackage\bin\x64\Debug\CascadiaPackage.build.appxrecipe
```

For another worktree, use an [isolated package](doc/dev-worktree-package.md)
instead. Its extraction step needs an MSIX, so change the package command
to `/p:GenerateAppxPackageOnBuild=true`. Keep identity, COM, single-instance
and E2E overrides uncommitted. Reuse installed hooks without changing global
hooks or marketplace registrations. Foreground input still shares the desktop.

### Launch and verify

- **Console host:** run `.\bin\x64\Debug\OpenConsole.exe` for x64 Debug.
  After a full `bz dbg` build, `opencon.cmd` in the same razzle CMD
  launches a temporary copy using `ARCH` and `_LAST_BUILD_CONF`.
- **Visual Studio:** F5 can deploy, so apply the deployment checks above
  first. Set `CascadiaPackage` as the startup project and both application
  and background task processes to **Native Only** in [Debug properties](doc/building.md#running--debugging).
  To avoid redeploying, attach to the verified running app PID instead.
- **WTA only:** Terminal prefers `wta.exe` beside `WindowsTerminal.exe`.
  A Cargo build does not update a running master. For live checks, refresh
  only that binary in this checkout's inactive, writable loose Dev layout.
  Never patch Store or an immutable test layout. Verify the hash against the
  Cargo output and start a fresh master/helper before claiming a live result.
- **Manual UI check:** deployment restarts the app only if it was running
  and `-NoRestart` was not set. For a cold start, set `$pfn` to the verified test
  package family name and launch it by identity, not a global alias:

```powershell
Start-Process explorer.exe -ArgumentList "shell:AppsFolder\${pfn}!App"
```

Verify the window's owning PID and executable path against the selected
package's `InstallLocation` and compare changed binary hashes with this build.
Reproduce the original scenario and check the expected result.

### Integration tests

Exercise the report driver without launching Terminal:

```powershell
pwsh -File test\e2e\Invoke-ItE2EReport.ps1 -Path 'test\e2e\selftests\DebugDeployment.Unit.Tests.ps1' -OutDir '.\Generated Files\ItE2E' -RequireNoSkips
```

For **live** tests, let the suite launch and close the app; do not open it
manually first. Replace `-Path` with the selected file under `test\e2e\tests`.
Check prerequisites with `pwsh -File test\e2e\bootstrap.ps1 -Check`.
Read the selected [ItE2E suite](test/e2e/README.md#prerequisites) for required
hashes, receipts and isolation. Set `$env:ITE2E_PACKAGE` to the exact test
package family name, or `Dev`/`Store` only where appropriate. No `Auto`.
Dev preflight can close existing windows; run from a different host against a
disposable test instance. Use a fresh `-OutDir` to preserve earlier reports.

## Project conventions

- Match nearby Microsoft copyright and MIT license headers. Follow the
  [C++ Core Guidelines and local style](doc/STYLE.md) for new code. Use WIL
  lifetime/error helpers. Prefer `HRESULT` over `NTSTATUS`; mark status APIs
  `[[nodiscard]]` and `noexcept`. Return no status if success is guaranteed.
  Keep exceptions out of legacy callers. Check WinRT lifetimes and thread
  affinity across awaits.
- Format changed files with `.clang-format` or `XamlStyler.json`. Reserve
  `runformat` in a razzle CMD for repository-wide C++ and XAML formatting.
- For settings, add an X-macro entry to the appropriate list in
  `src/cascadia/TerminalSettingsModel/MTSMSettings.h`, e.g.
  `X(bool, CopyOnSelect, "copyOnSelect", false)`. Preserve parent inheritance
  (`INHERITABLE_SETTING` in `IInheritable.h`) and JSON round trips (`JsonUtils.h`).
- Check `src/cascadia/inc/AgentRegistry.h` for providers, `AcpModelUtils.h`
  for commands and `src/features.xml` for [feature flag](doc/feature_flags.md) overrides.

## Ownership and invariants

See the [component map](ARCHITECTURE.md) for entry points.

```text
TerminalApp -> ConPTY helper per eligible tab -> ACP pipe -> master -> ACP stdio -> pooled agent CLIs
Session MCP -> owning helper -> confirmation -> wtcli.exe -> COM IProtocolServer -> TerminalApp
```

- Pre-warm one stashed helper per eligible tab. Wait for startup replay;
  skip suppressed tabs, existing agent panes, missing terminals, unavailable
  WTA or policy blocking all agents. Toggle by stashing/restoring, not
  destroying the session or chat. Route by window and tab, including after a drag.
- C++ does not speak ACP. Autofix hints must not wait for ACP: a subscribed
  helper queues fixes while connecting but cannot replay missed events.
- Session MCP routes requests; it never executes terminal actions. Keep
  mutations confirmation-gated. Agent-owned shell tools are separate.

## Runtime data and diagnostics

Use shared runtime path helpers for state, cache and logs. Never hard-code
`%TEMP%` or a bare `%LOCALAPPDATA%` path. Packaged state and cache live under
`Packages\<PFN>\LocalState\IntelligentTerminal` and
`Packages\<PFN>\LocalCache\Local\IntelligentTerminal` respectively.
Unpackaged builds fall back to `%LOCALAPPDATA%\IntelligentTerminal`.
In the cache's `logs\<package-version>\`, correlate `terminal-agent-pane.log`
with the master and relevant helper PID. See [WTA debug logs](tools/wta/README.md#debug-logs)
for filenames, rotation and `WTA_LOG`.
