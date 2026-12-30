# Know when to come back to a terminal tab

## See what your agents are doing

One agent is drafting tests. Another needs you to pick a test suite. Instead
of opening each tab to read the last line, look at the sidebar. It can show
progress, a question or a failure alongside the tab that reported it.

**Any agent that emits OSC 7501 can do this**, including a custom CLI your
team built. Run it in a terminal tab. You don't need to register it as an
agent or install session hooks to see its live status.

![The active GitHub Copilot tab is working on unit-test names. The background Pi tab shows Waiting for input.](images/pi-waiting-for-input.png)

Here, GitHub Copilot is still working while Pi waits for a test-suite choice
in an extension dialog. Intelligent Terminal shows its built-in Copilot
session status alongside the OSC 7501 status from Pi, a separately launched
CLI. Switch to Pi when you're ready to answer.

1. Press <kbd>Ctrl+Shift+S</kbd> to show the [sidebar](../README.md#sidebar).
   In its display options, enable **Status** for open tabs. Turn off
   **Agents only** if your CLI's tab is hidden.
2. Start a task in a CLI that reports status and switch tabs. For example, ask your
   coding agent to review a change and run the relevant tests. Keep your
   usual approval settings.
3. Watch the original tab. If the agent pauses for input, look for
   **Waiting for input** or **Permission requested**. Select that tab and
   answer in the CLI. When the agent resumes, its status can return to **Active**.

Intelligent Terminal displays what the CLI reports, not what it guesses from
chat text. See [what Claude Code, Codex, Pi and Crush report](program-status.md#agent-adoption-evidence).
Live tab status is separate from [session tracking](program-status.md#hooks-and-sessions).
If you also want to use your CLI in the docked pane, see
[how to add a custom agent](faq.md#4-can-i-use-a-custom-acp-compatible-agent-qwen-cline-goose-cursor-).

## Show live status from your own tools

See how far a data import has got, whether a build failed, or which job needs
your decision, without reopening each tab. Your application can report these
updates directly. If you don't own the tool, [wrap its command](#add-live-status-to-a-tool-you-already-use)
to show when it starts and how it ends. Neither approach requires an AI agent.

### Watch a background release pause for your approval

You're reviewing a change while a release runs in another tab. If the tests
fail, you need to investigate. If they pass, the next decision is whether to
publish. The sidebar can show **Error** or **Permission requested** so you
know which decision you're coming back to.

![Annotated sidebar: Release preview needs approval, Other work stays active, and Wrapped tests has already completed.](images/osc-7501-background-work.png)

The release preview needs an answer; the wrapped test runner doesn't. Both
reported their status while **Other work** stayed selected.

In the sidebar's display options, turn on **Status** and turn off **Agents only**
so ordinary shells are visible. The same release demo is available in two
languages. Open either full source file below, choose GitHub's **Download raw file**,
and run it from your download folder. It doesn't build or publish anything.

**[PowerShell 7](samples/program-status.ps1)**

Review the downloaded script first. If `RemoteSigned` blocks the file because
it was downloaded, unblock just that trusted copy with
`Unblock-File -LiteralPath .\program-status.ps1`. You don't need to change
your execution policy.

```powershell
pwsh -NoProfile -File .\program-status.ps1
```

**[Python 3](samples/program-status.py)**

```shell
python program-status.py
```

![PowerShell shows Error: Publish failed. Python shows Permission requested while the dashboard waits at 80% for a decision.](images/script-permission-request.png)

Switch to another tab before the demo reaches 80%. Watch the release tab
report build and test progress, then stop at **Permission requested**.
Return to it and press `y` then Enter to simulate publishing, `f` then Enter
to simulate a failure, or Enter alone to skip. The sidebar shows the result.
At the result prompt, press `r` then Enter to replay, or Enter alone to
clear the status and exit.

To reproduce the two-demo screenshot, run both versions in separate tabs,
choose `f` in PowerShell, then switch to Python while it's still waiting.

### Add live status to a tool you already use

Send an [OSC 7501 report](https://www.superlogical.com/rex/docs/build/program-status#examples)
to the terminal when a task changes state. Use the same task ID for each
update. Both approaches produce the [same kind of sidebar status](#watch-a-background-release-pause-for-your-approval);
the difference is what each can report.

**If you can change the tool,** report each milestone where it happens.
The table shows OSC 7501 fields, not commands for a particular shell.

| What the tool knows | OSC 7501 fields | Can a simple command wrapper report it? |
| --- | --- | --- |
| Ready, with no task running | `state=idle` | Yes, if the wrapper stays open between runs |
| A task is running | `state=working` | Yes, just before launching the command |
| How far the task has progressed | `state=working:progress=50` | Only if the tool exposes progress |
| Waiting for an answer | `state=blocked:kind=question` | Only if the wrapper owns the prompt or the tool exposes that state |
| Waiting for approval | `state=blocked:kind=permission` | Same as a question |
| Waiting for sign-in | `state=blocked:kind=auth` | Only if the wrapper knows sign-in is pending |
| Finished successfully | `state=done` | Yes, from a successful exit |
| Failed | `state=error` | Yes, from a failing exit |
| Remove a task's status | `state=clear` | Yes, when no longer needed |

For example, write these bytes to the terminal when progress reaches 50%:

```python
print("\x1b]7501;id=tests:state=working:progress=50\x1b\\", end="", flush=True)
```

In another language, write the same sequence: `ESC ] 7501 ;` followed by
the fields and `ESC \`, without spaces or a trailing newline. Add `id` to
name the task and `msg` for a short, base64-encoded UTF-8 description.

Your application still asks for and enforces approval. Reporting a state does
neither. Use `clear` to remove a result when it's no longer relevant.

**If you can't change the tool,** wrap its command to report when it starts
and whether it passes. The **Wrapped tests** tab above shows the result.
In Bash, paste this in a directory where
`python -m unittest discover` normally runs your tests. You can substitute
another executable and its arguments, not a shell function or pipeline.

```bash
run_tests() {
  local code
  printf '\033]7501;id=tests:state=working:msg=UnVubmluZyB0ZXN0cw==\033\\' >&2
  if command "$@"; then
    printf '\033]7501;id=tests:state=done\033\\' >&2
  else
    code=$?
    printf '\033]7501;id=tests:state=error\033\\' >&2
    return "$code"
  fi
}
run_tests python -m unittest discover
```

The wrapper sends status to the terminal on stderr, leaving stdout available
for test results. The `msg` is **Running tests** encoded as base64 UTF-8.
The wrapper preserves the command's exit code. It can't infer a percentage
or a hidden approval prompt. For those, report from the application itself.
Keep stderr connected to the terminal; multiplexers such as tmux can filter
[status reports](program-status.md#lifecycle-and-limits).

### Track foreground Bash commands automatically

For Bash 4.4+ (Git Bash, WSL, and remote Linux or macOS SSH sessions), the
[sample Bash integration](samples/osc-7501-shell-integration.sh) reports
foreground command activity automatically using `PS0` and `PROMPT_COMMAND`
without calling external processes or changing your visible prompt.

Review the script first, place it in `~/.intelligent-terminal/`, and source it
near the end of `~/.bashrc` after custom prompt frameworks:

```bash
[ -f "$HOME/.intelligent-terminal/osc-7501-shell-integration.sh" ] && . "$HOME/.intelligent-terminal/osc-7501-shell-integration.sh"
```

- **Status and duration:** Reports **Active** with a sanitized command label
  while running, **Error** with the exit status on failure, and **Completed** with
  elapsed time after 2 seconds (override with `OSC7501_MIN_DONE_SECONDS`).
- **Noise filtering:** Suppresses shell completion badges for fast successful
  commands under the threshold (letting `OSC 133;A` clear transient working
  state without erasing application-reported results from successful commands)
  and clears retained badges on empty prompts or `Ctrl+C` (`SIGINT`)
  cancellations.
- **Interactive CLIs and comments:** Skips comment-only lines and interactive
  TUIs or agent CLIs (`copilot`, `claude`, `codex`, `gemini`, `opencode`,
  `agy`, `pi`, `crush`, `vim`, `nvim`, `less`, `ssh`, `tmux`, plus custom
  names in `OSC7501_INTERACTIVE_COMMANDS`).
- **SSH and local coexistence:** Coexists with Intelligent Terminal's
  installed Bash integration locally and emits only `OSC 7501` plus
  `OSC 133;A`/`133;B` boundaries over interactive SSH.
- **Limits:** Under `HISTCONTROL=ignoreboth` (or `ignorespace` combined with
  `ignoredups`/`erasedups`), an unrecorded space-prefixed command immediately
  following a skipped TUI/agent session stays untracked until a recorded command
  runs, and repeating the same recorded command falls back to the generic
  `Command` label. Non-zero exits (other than skipped commands and
  `Ctrl+C`/`Ctrl+Z`) and successful commands exceeding `OSC7501_MIN_DONE_SECONDS`
  replace any root-level `OSC 7501` status emitted by the child application with
  the shell's exit or completion badge.
