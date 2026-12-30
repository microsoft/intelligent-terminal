# wt-agent-hooks

Static plugin/extension bundle that forwards CLI agent lifecycle events from
**Claude Code**, **Copilot CLI**, **Codex CLI**, **Gemini CLI**, **OpenCode**, and **Antigravity**
to Windows Terminal (WTA)
via `wtcli`. This lets the WTA agent pane display real-time tool
use, prompts, and session events from any agent CLI session running in another
pane.

## Layout

This directory is the **single source of truth** for everything WTA installs
into the supported CLIs. Each CLI gets its own self-contained subtree that is
passed verbatim to that CLI's marketplace / extensions command:

```
wt-agent-hooks/
├── claude/                                 # passed to `claude plugin marketplace add`
│   ├── .claude-plugin/marketplace.json
│   └── wt-agent-hooks/                     # the plugin folder Claude copies into ~/.claude/
│       ├── .claude-plugin/plugin.json
│       └── hooks/hooks.json                # native wtcli agent-hook commands
├── copilot/                                # passed to `copilot plugin marketplace add`
│   ├── .github/plugin/marketplace.json      # Copilot-native marketplace
│   └── wt-agent-hooks/
│       ├── plugin.json                      # Copilot-native root manifest
│       └── hooks/hooks.json                 # --cli-source copilot, direct exec + args
├── gemini-extension/                       # passed to `gemini extensions install`
│   ├── gemini-extension.json
│   └── hooks/hooks.json                    # 7 native hook commands
├── codex/                                  # passed to `codex plugin marketplace add`
│   └── wt-agent-hooks/hooks/hooks.json     # native hook commands
├── opencode/                                # selected by the installed CLI version
│   ├── plugin.json                          # managed bundle version
│   ├── shared/bridge.js                     # common native wtcli transport
│   ├── v1/wt-agent-hooks.js                  # V1 function entrypoint
│   └── v2/                                  # V2 local package with server + client
│       ├── package.json                     # exports "." and "./tui"
│       ├── wt-agent-hooks.js                # server hooks, explicit pane bindings
│       ├── server.js                        # local-directory discovery entrypoint
│       ├── tui.js                           # client sends pane/session identity
│       └── rpc.js                           # versioned client/server contract
└── hook-debug/                             # dev utility, not part of the install bundle
    └── state-logger.ps1
```

Every integration dispatches through the native `wtcli agent-hook` command,
invoked directly from `hooks.json` with no script or batch launcher in between.
Claude and Copilot share non-version plugin metadata and common lifecycle hooks;
Copilot additionally subscribes a successful tool-return hook.

Hook versions are independent per provider. Bump only the manifest for the
provider whose installed payload changes; for Claude and Copilot, also update
that provider's marketplace plugin version. Keep the already-shipped versions
of unchanged providers: do not roll them back to undo a coordinated release.
Update only that provider's exact expected release version in the version-policy
test with its manifest; unrelated providers keep their own expected versions.
Reconciliation compares each provider's installed version against its own
bundle version. A JavaScript-only OpenCode change still needs a version bump
because its installed plugin is a copy, not a live link to the bundle.

## How install works

The first-run setup installs hooks for the agent selected in FRE. Afterward,
automatic reconciliation runs when session management is enabled at
`wta-master` startup, when the setting changes from off to on, and when the
selected built-in agent changes. Manual repair remains available through
`wta hooks install`. All paths use the same locked install/upgrade planner.

To limit startup memory, the master runs plugin and marketplace queries
sequentially. It can skip them for up to 24 hours after a successful CLI
verification of a live Copilot installation or a supported Claude, Codex or
Gemini installation. Each provider has a separate, package-local cache stamp
based on the launcher, WTA, hook bundle, configuration and installed files.
An expired stamp, missing file, changed registration or unsupported layout
requires fresh verification. Failed checks and filesystem fallbacks never
produce stamps. OpenCode still probes its API version; Antigravity checks its
local files. Manual status and repair commands bypass the startup cache.

```
           wta hooks install
                   │
             status + plan
        ┌──────────┼──────────┐
        ▼          ▼          ▼
       skip    install_one  upgrade_one_cli
                   │          │
                   └────┬─────┘
                        ▼
          native install / update / reinstall
```

Reconciliation installs a missing bridge for every detected CLI in scope and
uses each CLI's own update command for an existing stale bridge, because a
second `install` is a no-op once the plugin is registered.
`wta hooks install --force` bypasses this plan and reruns the first-install
flow as a manual recovery path when status cannot observe the real problem.
It still skips hooks disabled in the CLI's settings or whose enablement
configuration cannot be verified.

Bundle resolution chain (first hit wins, see
`agent_hooks_installer::bundle::candidate_roots`):

1. `WTA_HOOKS_BUNDLE_DIR` env var — explicit override (highest priority).
2. `<dir-of-current-exe>/wt-agent-hooks/` — where MSIX deposits the bundle
   next to `wta.exe` (configured by `CascadiaPackage.wapproj`'s Content glob).
3. Walk parents of `current_exe()` looking for `tools/wta/wt-agent-hooks/` —
   dev-tree fallback.
4. Materialize the embedded `include_str!` blobs into
   `%LOCALAPPDATA%\IntelligentTerminal\hook-bundle-fallback\<cli>\` —
   last-resort safety net for "MSIX layout changed and we forgot to update
   `candidate_roots`".

### OpenCode installation

OpenCode has no hook marketplace. `wta hooks install --cli opencode` checks
the default host `opencode --version` and copies the matching adapter into
`%XDG_CONFIG_HOME%\opencode\plugins\` (default: `%USERPROFILE%\.config\opencode\plugins\`).

| Situation | What to expect or do | Why |
| --- | --- | --- |
| V1 | WTA installs `wt-agent-hooks.js` and `wt-agent-hooks\bridge.js`. | V1 loads a function export. |
| V2 | WTA installs one `wt-agent-hooks\` package. Update the server and TUI together, then reopen running TUIs. | The two entrypoints share a binding protocol. |
| Switch between V1 and V2 | Restart Intelligent Terminal to refresh the adapter and ACP connection. | Both use the default CLI. History is not merged across versions. |
| Version unknown or probe timed out | The installer leaves the plugin untouched. Use `WTA_LOG=debug` to compare detected and installed versions. | The ACP protocol version cannot identify the required adapter. |

## Event vocabulary

### Antigravity CLI

The `antigravity` subtree contains a native `plugin.json`, `hooks.json`, and a
separate ownership/version marker. `wta hooks install --cli antigravity` invokes
`agy plugin install` and verifies the copied files under
`~/.gemini/config/plugins/wt-agent-hooks`; it commits the version marker last.
The status reader combines `import_manifest.json` and the plugin's enablement in
`config.json`. Existing `local-install` registrations are also recognized when
the plugin has an Intelligent Terminal ownership marker or managed descriptor.
These legacy plugins are uninstalled through `agy` before reinstalling, because
native install otherwise retains the old entry alongside its new registration.
The same migration repairs a partial reinstall with one entry from each source;
duplicate entries from the same source or foreign sources are rejected.
Ordinary upgrades use native install directly. Uninstall checks
ownership and invokes the native plugin manager, then verifies removal. If the
native CLI is absent, cleanup fails explicitly without rewriting shared JSON or
discarding managed files. This does not claim a cross-provider filesystem transaction.

`PreInvocation` maps to `agent.prompt.submit`, and `Stop` maps to `agent.stop`
only when `fullyIdle` is true; provider errors become `agent.error`. Antigravity
does not subscribe `PreToolUse`: its hook response participates in the provider's
permission flow, so using it for telemetry would change native approval behavior.
This intentionally leaves Antigravity without per-tool starting events. The native
bridge projects `conversationId` and the first `workspacePaths` entry onto the
shared session/cwd fields and drops transcript, model, artifact and
injected-content metadata. Only callbacks with a CLI transcript are accepted,
because the upstream plugin directory is also shared by other Antigravity
frontends. The ordinary `WT_SESSION`/COM gate still suppresses shared ACP
processes.

Antigravity's Windows hook executor splits the command into argv without stripping
quote characters. Keep the script after PowerShell's `-Command` **unquoted**:
PowerShell joins those arguments into a script. Quoting the entire script instead
makes PowerShell evaluate a string literal and print the script rather than execute
it. This uses the same readable `try`/`catch` guard as the Codex and Gemini
hooks, with no Base64 or additional launcher:

```text
powershell.exe -NoLogo -NoProfile -NonInteractive -Command try { wtcli.exe agent-hook --cli-source antigravity --event agent.prompt.submit } catch { }; [Console]::Out.WriteLine('{}'); exit 0
```

Antigravity parses hook responses as JSON even though `wtcli agent-hook` itself is
silent. `PreInvocation` and `Stop` return `{}` without injecting steps or
requesting that the execution loop continue. No managed hook runs in the
`PreToolUse` permission path.

The executable bundle tests reproduce the provider's Windows argv dispatch, rather
than incorrectly treating the command as a PowerShell or Bash shell expression.
The `antigravity-wsl` bundle uses a Bash launch guard and single-quotes the readable
PowerShell script so Bash preserves its inner double quotes.
Child-scoped `WSLENV` propagation preserves the distro and actual hook cwd for
callbacks without mounted-workspace metadata.
Its guard returns the same event-specific response even outside Terminal or when
Windows interop is unavailable. The bridge never automatically grants provider
tool permissions. WSL plugins are installed separately
with the in-distro `agy plugin install`, not by host-profile reconciliation.
The bridge uses that source metadata, or queries only the exact pane's shell
metadata (no terminal text), so WSL sessions keep their distro even when a
delegated CLI starts without an interactive shell prompt. No dedicated session-start/end or notification hook
exists in the exercised API; shell/pane lifecycle supplies exit detection.

The ordinary CLI and native ACP server use different default history stores.
Do not treat an ACP session ID as a CLI `--conversation` ID or claim cold-start
CLI history enumeration from ACP `session/list`.

WTA normalises hook events from all supported CLIs into a single set of topic
names. Event vocabularies differ per CLI:

| WTA event topic         | Claude Code            | Copilot CLI            | Gemini CLI       |
| ----------------------- | ---------------------- | ---------------------- | ---------------- |
| `agent.session.start`   | `SessionStart`         | `SessionStart`         | `SessionStart`   |
| `agent.session.end`     | `SessionEnd`           | `SessionEnd`           | `SessionEnd`     |
| `agent.notification`    | `Notification`         | `Notification`         | `Notification`   |
| `agent.prompt.submit`   | `UserPromptSubmit`     | `UserPromptSubmit`     | `BeforeAgent`    |
| `agent.tool.starting`   | *(not subscribed)*     | *(not subscribed)*     | `BeforeTool`     |
| `agent.tool.finished`   | *(not subscribed)*     | `PostToolUse`          | *(not emitted)*  |
| `agent.error`           | `StopFailure`          | `StopFailure`          | *(not emitted)*  |
| `agent.stop`            | `Stop`                 | `Stop`                 | `AfterAgent`     |
| `agent.subagent.stop`   | *(not subscribed)*     | *(not subscribed)*     | *(not emitted)*  |

All event names are validated against each CLI's documented hook catalog.
`StopFailure` is the Claude-documented name for "turn ended due to API
error" — earlier wta builds shipped an undocumented `ErrorOccurred` name
which is no longer used. Gemini's manifest has no native equivalents for
the failure topics, so those rows are silent on Gemini.

Copilot background shell/agent completion notifications are informational and
leave the existing status unchanged, including an unanswered approval/question.
Both `notificationType` and `notification_type` are recognised. Its permission
and question notifications still mark the session Attention (Waiting for input).

**Hooks and OSC activity share one read projection.** Observed OSC 9;4 progress
in the same confirmed agent pane takes precedence over hook Idle/Working:
states 1/3 display Working and states 0/4 display Idle. An unobserved default zero
does not override hooks. OSC never replaces hook Attention, Error, or
ended/historical status. The shared
registry applies this rule to pane metadata, session lists and status deltas
without changing the underlying hook state or reading transcript activity.
Complete is a UI projection of Idle, so it is withheld while OSC reports Working.

A notification
that enters Attention (Waiting for input) starts a 10-second receipt-time
cooldown for that session. All successful `PostToolUse` returns during that
window are ignored, regardless of tool name or provider timestamp. Another
blocking notification restarts the window; informational notifications do not.
Ignored returns do not extend it or change the waiting reason, current tool,
binding, or activity time. The deadline is retained in session snapshots.

Only `Stop` ends the hook turn as Idle, including during the cooldown; the
OSC arbitration above determines effective Idle/Working activity. A new prompt,
errors, and session/pane closure retain their normal transitions. Expiry alone
does not change status: a subsequent successful tool return can restore Working
(Active), but a source timestamp older than the newest waiting notification is
still ignored. Numeric Unix milliseconds and RFC 3339 source timestamps are
supported through `9999-12-31T23:59:59.999Z` (`253402300799999` Unix milliseconds).
Out-of-range source times are treated as invalid, including RFC 3339 offsets
that cross that UTC boundary. Missing/invalid source timestamps do not bypass
the receipt-time cooldown. Late returns do not reactivate Idle, Error, or closed sessions.
This is deliberately session-level,
time-window behavior, not per-request approval matching. A quick approval can
remain Waiting until a later accepted event or Stop, and an unrelated parallel
tool returning after the cooldown can still replace an unanswered wait. No
transcript permission events are mixed into a hook-owned session. The original
hookless file-watcher fallback remains unchanged.

Two topics keep a routing arm in `app.rs` that outlives their subscription in
the Claude and Copilot bundles: `agent.subagent.stop`, which no shipped manifest
claims at all, and `agent.tool.starting`, which Gemini still sends as
`BeforeTool` in the table above and OpenCode still sends through the plugin API
described below. The arms stay so a CLI that adds the event later, or a bundle a
user installed earlier, is routed rather than mis-handled.

**Other providers keep their existing tool-completion behavior.** `app.rs`
discards their `agent.tool.finished` / `agent.tool.failed` events because tool
completion does not end a turn. Copilot deliberately pays the per-tool native
process and COM round-trip cost to recover activity without reading permission
records from files; no hook shell is started, and tool completion does not map to Idle.

**Copilot's `PreToolUse` remains unsubscribed**: `agent.tool.starting` is still
subscribed by Gemini (`BeforeTool`) and OpenCode (`tool.execute.before`), and
`app.rs` still routes it. Copilot kept it for the Attention path `app.rs` synthesizes when
`tool_name` names a user-input tool, which was the only signal available while
Copilot's `Notification` hook did not cover questions. It does now: on 1.0.81-2
a single `AskUserQuestion` produces both the tool hook and a `Notification`,
~0.9 s apart, each carrying the question text. Measured cost of the duplicate
was ~536 ms per tool call — ~388 ms of it `pwsh` startup — on a **fail-closed**
hook, so the CLI blocks on it. Turn-level Working is unaffected because
`UserPromptSubmit` already maps to `ToolStarting`; what is given up is the
tool's name in the session row, not its status.

### OpenCode V2 client/server ownership

Both OpenCode adapters report root sessions as `opencode`. V2 clients can
share a server, so the interactive TUI calls `wtcli` with its own `WT_SESSION`
and `WTCLI_PATH`. The server environment, project directory and shared tab
list cannot identify the pane that owns a session.

| Scenario | What happens | Why |
| --- | --- | --- |
| Open a session in another pane | The new pane takes ownership. To take it back, navigate away and back in the original TUI. | Polling and shared `session.viewed` events do not indicate local navigation. |
| Return home or switch sessions | The TUI releases the previous binding without cancelling execution. | Leaving a view does not end the session. |
| Server plugin reloads while the TUI stays open | If the replacement server reports a lost binding, the next 30-second check can reclaim an unowned session. | Reconnecting alone should not take a session from another pane. |
| Recovery APIs are missing | Normal binding still works, but automatic recovery is unavailable. | The server needs `ctx.session.get`, `ctx.permission.list` and `ctx.session.form.list` to verify execution and pending input. |
| Answer a question | V2 checks for remaining permissions or forms before clearing Attention. Without those APIs, replies map to `agent.prompt.submit` as in V1. | One reply may not resolve every request. |
| Run `opencode run` or `mini` | These clients can appear in ACP history without live pane status. | They do not load the interactive TUI that binds a session to a pane. |

Adapter component checks (no model calls or Terminal configuration edits):

```powershell
node --experimental-vm-modules --test tools\wta\tests\opencode-hooks.test.mjs
node --experimental-vm-modules --test test\e2e\selftests\OpenCodeHooks.test.mjs
cargo test --target x86_64-pc-windows-msvc --manifest-path tools\wta\Cargo.toml opencode
```

These checks use controlled SDK inputs. For real loader tests, see
[`test/e2e/README.md`](../../../test/e2e/README.md).

References:
- Claude: <https://docs.claude.com/en/docs/claude-code/hooks>
- Gemini: <https://github.com/google-gemini/gemini-cli/blob/main/docs/hooks/reference.md>
- OpenCode: <https://opencode.ai/docs/plugins/>
- OpenCode V2 migration: <https://opencode.ai/v2/docs/build/plugins/migrate-v1/>
- OpenCode V2 plugin RPC: <https://opencode.ai/v2/docs/build/plugins/rpc/>

## Hook bridge

```
Agent CLI ─── hook fires ──▶ wtcli agent-hook ──▶ WTA
                             (stdin JSON + COM)
```

The native bridge reads the hook JSON from stdin and wraps it as
`{cli_source: <claude|codex|copilot|gemini|opencode>, agent_session_id: <sid>, payload: <hook_data>}`,
then publish an `agent_event` through Terminal's COM protocol. The `cli_source`
field is hard-coded per CLI in `hooks.json`; env-var heuristics are unreliable
because Copilot CLI inherits Claude's plugin shape and sets
`CLAUDE_PLUGIN_ROOT`, making it indistinguishable from a real Claude run.

`wtcli agent-hook` requires `WT_COM_CLSID` and `WT_SESSION`, writes nothing, and
always exits successfully. The shared ACP process has no `WT_SESSION`, so its
redundant hooks are dropped and cannot be incorrectly attributed to the active
shell pane.

### Known limitation: Codex managed daemon pane identity

Codex's shared managed app-server can execute hooks for a new CLI session using
the environment inherited when the daemon first started. If that was another
tab, `wtcli agent-hook` receives the old tab's `WT_SESSION` even though the
hook payload contains the new session ID and correct cwd. Terminal cannot bind
the event to the new pane; if the old pane is closed, explicit pane lookup fails
with `0x80070490`. This is distinct from the shared WTA ACP process, which has
no pane identity and whose redundant hooks are dropped.

Reproduced with Codex 0.162.1 on Windows: a new tab's hooks kept reporting the
previous pane. Starting the CLI in that same tab with `codex --no-daemon`
reported its actual pane, bound the session, and updated Rich Tab. This is a
per-invocation workaround, not a change to the user's default Codex command.
Do not substitute the focused pane or relax pane ownership checks: a durable
fix needs authoritative per-client pane identity from Codex. Track the
upstream issue at <https://github.com/openai/codex/issues/48500>. Copilot and
Claude bound their tested sessions correctly; Gemini has not had the same
cross-tab test.

### Gemini CLI cwd semantics

Gemini CLI has no built-in command to switch the current process cwd within
an interactive session. `/directory add` only adds workspace directories; it
does not change cwd and must not be treated as an agent cwd update. To run
Gemini from another cwd, exit, change the shell directory, and start Gemini
again; that tests a new session rather than an in-session cwd transition.
Gemini's existing `BeforeAgent` hook includes `cwd` and already serves prompt
activity; WTA reuses that field to correct a known session's recorded cwd on
the next prompt. No separate cwd-change hook or extra hook invocation is
needed. Cross-tab Gemini pane attribution has not yet been verified.

**A shared `command` field must stay shell-agnostic.** Each CLI decides for
itself which shell interprets that string. For hooks with a documented
platform-specific override, use that override instead:

```
wtcli.exe agent-hook --cli-source <cli> --event <topic>
```

A bare executable name with plain arguments: nothing for PowerShell to read as
an expression, no `cmd.exe` metacharacters, and nothing bash rewrites.

| CLI | Hook shell | How we know |
| --- | --- | --- |
| Copilot | None (`exec` + `args`) | [GitHub hooks documentation](https://docs.github.com/en/copilot/reference/hooks-reference#command-hooks) |
| Codex | Session-selected shell | `commandWindows` selects the text, not the shell; Windows sessions may run hooks through PowerShell or cmd.exe |
| Gemini | PowerShell | `hookRunner.ts` → `getShellConfiguration()` resolves ComSpec-powershell → `pwsh.exe` → `powershell.exe`, with no `cmd.exe` branch |
| Claude | **bash** (`/usr/bin/bash`) | its own debug log reports `/usr/bin/bash: line 1: …` |

Spellings that were tried and failed, each in a shell that had not been
considered at the time:

| Spelling | Fails in | Why |
| --- | --- | --- |
| `"<path>/agent-hook.cmd" …` | PowerShell | a leading quoted string is an expression, so the words after it are a parse error |
| `& "<path>/agent-hook.cmd" …` | `cmd.exe` | `&` is a command separator with nothing before it — and this one still *parses* in PowerShell, which is what made it look correct |
| `cmd /c "wtcli.exe … & exit 0"` | **bash** | MSYS path conversion rewrites `/c`, so `cmd.exe` launches interactively, prints its banner, echoes the hook payload, and never runs the bridge — while still exiting 0, so the CLI reports the hook as successful |

That last row is why `agent_hooks_installer_tests` executes every shipped
command under PowerShell, `cmd.exe`, **and** bash rather than reasoning about
which shell each CLI uses. Exit status alone is not enough evidence that a hook
worked.

### Surviving an Intelligent Terminal uninstall

`wtcli.exe` reaches `PATH` through the MSIX app-execution alias, which uninstall
deletes — but the hook config stays registered with each CLI. From that moment
the hook runner, not the bridge, decides how to report a missing command.
Copilot's `preToolUse` hook is fail-closed, so subscribing an unguarded bridge
to that event could deny tool calls in every later session:

```
✗ Echo a probe marker string (shell)
  └ Denied by preToolUse hook from "…" (hook errored)
```

### Copilot runs without a hook shell

Copilot subscribes only to `SessionStart`, `SessionEnd`, `Notification`,
`UserPromptSubmit`, `PostToolUse`, `StopFailure`, and `Stop`, never `PreToolUse`
or other tool-permission events. All seven handlers use the documented
direct-executable form:

```json
{
  "type": "command",
  "exec": "wtcli.exe",
  "args": ["agent-hook", "--cli-source", "copilot", "--event", "agent.session.start"],
  "timeoutSec": 5
}
```

This removes the PowerShell or bash startup from every callback. Copilot passes
the hook JSON directly to the native process on stdin; arguments do not pass
through shell parsing. `exec` must not be combined with `command`, `powershell`,
or `bash`. Use a Copilot CLI version that supports `exec` and `args`; the local
validation version is 1.0.98. No shell fallback is shipped.

An isolated Copilot CLI 1.0.98 prompt delivered native session-start, prompt,
stop, and session-end callbacks with the expected argument vector and JSON
stdin. The same prompt still completed when every hook executable was missing.

The native bridge already stays silent and exits successfully when Terminal
identity is absent or event forwarding fails. If `wtcli.exe` itself is missing,
it cannot start and Copilot can report a hook error; the removed shell guards
no longer hide that error. Keep these handlers off fail-closed tool-permission
events. The existing five-second timeout still bounds a hung bridge, and the
CLI's plugin manager can remove a stale hook registration.

Claude has no `powershell` / `bash` field pair, but it does document a `shell`
field accepting `"bash"` or `"powershell"`, so it pins the shell and guards
inside `command` instead:

```json
{
  "type": "command",
  "command": "command -v wtcli.exe >/dev/null 2>&1 && wtcli.exe agent-hook --cli-source claude --event <topic>; exit 0",
  "shell": "bash"
}
```

Pinning is what makes this safe. Claude defaults to bash but falls back to
PowerShell when Git Bash is absent, and a guard written for the wrong shell is
noisy *even when the bridge is present* — measured both ways — so the guard and
the `shell` field have to agree. bash is also the cheaper of the two to start
(~62 ms versus ~380 ms for PowerShell).

Gemini has neither field pair, but it does not need one: its
`getShellConfiguration()` has no non-PowerShell branch on Windows — a
PowerShell `ComSpec`, then `pwsh.exe`, then a `powershell.exe` fallback, all
three returning `shell: "powershell"`. That single-shell guarantee makes it safe
to write the PowerShell guard straight into `command`:

```json
{
  "type": "command",
  "command": "try { wtcli.exe agent-hook --cli-source gemini --event <topic> } catch { }; exit 0"
}
```

Codex has neither field pair nor a `shell` field either, and needs the same
PowerShell guard as Gemini:

```json
{
  "type": "command",
  "command": "try { wtcli.exe agent-hook --cli-source codex --event <topic> } catch { }; exit 0"
}
```

Codex shipped the bare spelling until 0.1.5, on the theory that its marketplace
entry points at the package directory, so an uninstall would take the plugin
with it and the hook would never load. A manual run disproved that: Codex keeps
its own copy under `~/.codex/plugins/cache/<marketplace>/<plugin>/<version>/`,
outside the package, and `enabled = true` plus the trusted hashes stay in
`~/.codex/config.toml`. With the bridge gone the hooks still load, still run,
and Codex reports every one of them in the conversation:

```text
• UserPromptSubmit hook (failed)
  error: hook exited with code 1
```

That exit code is also what settles the shell. An unresolvable command exits 1
under PowerShell, 9009 under `cmd.exe`, and 127 under bash, which confirms the
`pwsh.exe -NoProfile -Command` dispatch already recorded in the shell table
above — so the guard is written for PowerShell rather than guessed.

Current state with the bridge missing:

| CLI | Mechanism | Result |
| --- | --- | --- |
| Copilot | Direct `exec` + `args` | CLI logs the launch failure; session continues (fail-open) |
| Claude | `shell: "bash"` + `command -v` guard | exit 0, silent |
| Gemini | PowerShell guard in `command` | exit 0, silent |
| Codex | POSIX guard in `command`, cmd.exe wrapper in `commandWindows` | exit 0, silent in both Windows shells |
| OpenCode | JS `try`/`catch`, output ignored | exit 0, silent |

OpenCode needs none of this: its plugin spawns `wtcli.exe` through an argv array
rather than a shell string, already gates on `WT_COM_CLSID` / `WT_SESSION`,
ignores both output streams, and wraps the spawn in `try`/`catch`.

## Manual install (for testing without `wta` startup)

The auto-installer in `wta` is the supported path. For ad-hoc testing
against a freshly cloned repo:

```powershell
# Claude
claude plugin marketplace add .\wta\wt-agent-hooks\claude
claude plugin install wt-agent-hooks@wt-local

# Copilot
copilot plugin marketplace add .\wta\wt-agent-hooks\copilot
copilot plugin install wt-agent-hooks@wt-local

# Gemini
gemini extensions install .\wta\wt-agent-hooks\gemini-extension

# OpenCode (managed copy into ~/.config/opencode/plugins)
wta hooks install --cli opencode
```

## Troubleshooting

| Symptom                          | Where to look                                                                               |
| -------------------------------- | ------------------------------------------------------------------------------------------- |
| Hooks not firing (Claude)        | `~/.claude/logs/*.log` (or `claude --debug`); search for `hook` / `wt-agent-hooks`.         |
| Hooks not firing (Copilot)       | `~/.copilot/logs/process-*.log`; verify `Loaded N hook(s) from M plugin(s)`.                |
| Hooks not firing (Gemini)        | `~/.gemini/logs/*.log` and `gemini extensions list`.                                        |
| Hooks not firing (OpenCode)      | Check `hook-trace.log` and `WTCLI_PATH`. Bun cannot resolve the MSIX alias on `PATH`. |
| Events not reaching WTA          | `%LOCALAPPDATA%\IntelligentTerminal\logs\wta-ensure-host.log` — search for `agent_event`.   |
| Wrong `cli_source` reported      | Check `hooks.json` in the installed plugin folder — every command must contain `--cli-source <name>`. |

## Marketplace layouts

Claude uses its native `.claude-plugin/marketplace.json` and
`.claude-plugin/plugin.json` sentinels. Copilot uses its native
`.github/plugin/marketplace.json` location and a root-level `plugin.json`.
Both marketplaces declare `"source": "./wt-agent-hooks"`, so each CLI copies
the self-contained inner plugin folder into its writable plugin directory.
Gemini has no marketplace concept and reads the extension folder directly.

## Caveats

- **ACP modes may invoke plugin hooks.** `wtcli agent-hook` ignores invocations
  without `WT_SESSION`, including WTA's shared ACP processes. Agent-pane
  sessions are already tracked through ACP; only interactive CLI sessions in
  regular terminal panes produce hook-backed rows.
- **OpenCode ACP sessions are intentionally ignored by both adapters.**
  `OPENCODE_CLIENT=acp` suppresses V1 hooks and the V2 TUI sidecar. The V2 server
  registers its binding RPC regardless of its startup environment and forwards
  only explicitly bound client sessions. V1 additionally requires local Terminal context.
  Agent-pane sessions remain tracked by ACP, never by the shell hook bridge.
- **MSIX install paths include the package version.** They change on every
  upgrade, which is why `agent_hooks_installer` re-runs marketplace
  registration on every wta startup and strips stale entries before
  reinstalling.
- **Codex must re-trust the native commands once.** Codex hashes each hook
  command for trust, so replacing the PowerShell command with
  `wtcli agent-hook` requires reviewing the updated plugin through `/hooks`.
  The hashes are taken over the command string, not the bundle version, so a
  later version bump that leaves Codex's commands alone does not ask again.
