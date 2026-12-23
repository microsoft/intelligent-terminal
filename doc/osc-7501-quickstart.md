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

Open two tabs. In the sidebar's display options, turn on **Status** and turn off **Agents only**
so ordinary shells are visible. Paste this whole block into **PowerShell 7**
in the first tab, then switch to the second. This simulates a release without
building or publishing anything.

```powershell
& {
    function Show-Step($State, $Text) {
        $msg = [Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes($Text))
        [Console]::Write("`e]7501;id=preview:state=${State}:msg=$msg`e\")
    }
    Show-Step 'working:progress=50' 'Running tests'
    Start-Sleep 5
    Show-Step 'blocked:kind=permission' 'Publish the preview?'
    $answer = Read-Host 'Publish the preview? (simulation) [y/N]'
    if ($answer -eq 'y') {
        Show-Step done 'Preview published (simulation)'
    } else {
        Show-Step done 'Tests passed; publish skipped'
    }
}
```

Watch the first tab report **Running tests** at **50%**, then
**Permission requested**. Return to the first tab.
It's still waiting. Press Enter to skip or type `y` and press Enter to
simulate publishing. The script reports completion either way.

### Try the interactive release dashboard

Want to see what happens when a publish fails? Download either standalone
file with GitHub's **Download raw file** button. Run the matching command
from the download folder, or try both in separate tabs.

**[PowerShell 7](samples/program-status.ps1)**

```powershell
pwsh -NoProfile -File .\program-status.ps1
```

**[Python 3](samples/program-status.py)**

```shell
python program-status.py
```

![PowerShell shows Error: Publish failed. Python shows Permission requested while the dashboard waits at 80% for a decision.](images/script-permission-request.png)

To reproduce the screenshot, type `f` and press Enter in PowerShell, then
switch to Python. The sidebar keeps the failure visible while Python waits
for approval. Type `y` and press Enter to simulate success, or press Enter
alone to skip. At the result, type `r` and press Enter to replay, or press
Enter alone to clear the demo's status and exit.

### Add live status to a tool you already use

Send an [OSC 7501 report](https://www.superlogical.com/rex/docs/build/program-status#examples)
to the terminal when a task changes state. Use the same task ID for each
update. Both approaches produce the [same kind of sidebar status](#watch-a-background-release-pause-for-your-approval);
the difference is what each can report.

**If you can change the tool,** report each milestone where it happens.
The table shows OSC 7501 fields, not commands for a particular shell.

| What your tool is doing | OSC 7501 fields |
| --- | --- |
| Running tests, halfway through | `state=working:progress=50` |
| Waiting for approval | `state=blocked:kind=permission` |
| Finished successfully | `state=done` |
| Failed | `state=error` |

For example, write these bytes to the terminal when progress reaches 50%:

```python
print("\x1b]7501;id=tests:state=working:progress=50\x1b\\", end="", flush=True)
```

In another language, write the same sequence: `ESC ] 7501 ;` followed by
the fields and `ESC \`, without spaces or a trailing newline.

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
