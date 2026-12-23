#Requires -Modules @{ ModuleName='Pester'; ModuleVersion='5.0.0' }
# Release checklist §7 multi-window (C163, C167) — moving an agent-pane tab to a NEW window must
# preserve its chat, and closing the ORIGINAL window must leave the moved window (and its agent
# pane) alive. The tab move is driven via the "Move tab to a new window" command palette entry
# (moveTab window:new / Terminal.MoveTabToNewWindow) — a WT window action, so it needs the WT window
# to hold foreground (Send-WtWindowKey). When foreground can't be taken the case SKIPS.
#
# Chat preservation is asserted against the agent pane's OWN session id captured BEFORE the move
# (the agent pane keeps its ConPTY session across the window move; capture-pane by session id is
# window-agnostic). Reading via the jsonl newest-alive resolver would instead pick a different tab's
# pre-warmed pane, so we pin the id.

BeforeDiscovery { $script:Ready = [bool]((Get-AppxPackage | Where-Object { $_.Name -like '*IntelligentTerminal*' }) -and (Get-Command copilot -ErrorAction SilentlyContinue) -and (Get-Command winapp -ErrorAction SilentlyContinue)) }

BeforeAll {
    function Wait-MultiWindowSeedTurn {
        param($App, [string]$AcpSessionId)
        $pattern = 'forwarding prompt.*helper_id=HelperId\((\d+)\).*session_id=SessionId\("' +
            [regex]::Escape($AcpSessionId) + '"\)'
        Assert-Log -App $App -Name 'wta-main_master.log' -Pattern $pattern -TimeoutSec 20
        $forwarded = [regex]::Match((Get-ItLogText -App $App -Name 'wta-main_master.log' -SinceStart), $pattern)
        $forwarded.Success | Should -BeTrue -Because 'the seed turn must have reached the pinned ACP session'
        Assert-Log -App $App -Name 'wta-main_master.log' `
            -Pattern ('prompt completed.*helper_id=HelperId\(' + $forwarded.Groups[1].Value + '\)') -TimeoutSec 60
    }
}

Describe 'Feature §7 multi-window: move agent tab to new window' -Tag 'Feature' -Skip:(-not $script:Ready) {
    BeforeAll {
        Import-Module (Join-Path $PSScriptRoot '..\ItE2E\ItE2E.psd1') -Force
        $script:app = Start-Terminal -Package (Get-ItTestPackage) -PassFre $true -Settings @{ acpAgent = 'copilot'; showAgentBottomBar = $true }
    }
    AfterAll { if ($script:app) { Stop-Terminal -App $script:app } }

    It 'Move tab to new window preserves chat (agent chat survives the move to a new window)' {
        if (-not (Test-WtWindowKeyFocusable -App $script:app)) { Set-ItResult -Skipped -Because 'WT window cannot take foreground for the Ctrl+Shift+P command palette'; return }
        Open-AgentPane -App $script:app | Out-Null
        Wait-AgentReady -App $script:app -TimeoutSec 60 | Out-Null
        # Pin the agent pane's session id + seed a chat marker BEFORE creating a 2nd tab.
        $script:agentSession = Get-AgentPaneSession -App $script:app
        $script:agentSid = $script:agentSession.PaneSessionId
        $script:agentSid | Should -Not -BeNullOrEmpty -Because 'the agent pane must have a session id to pin'
        $marker = "MWMARK$(Get-Random -Maximum 999999)"
        Initialize-LogOffsets -App $script:app | Out-Null
        Send-AgentPrompt -App $script:app -Text "Remember the token $marker. Reply OK." | Out-Null
        (Test-Until -TimeoutSec 20 -IntervalSec 1 -Condition { (Get-WtCapture -App $script:app -SessionId $script:agentSid -MaxLines 40) -match $marker }) |
            Should -BeTrue -Because 'the marker must be in the agent chat before the move'
        # A 2nd tab so the source window survives the move (moveTab moves the ACTIVE tab).
        New-WtTab -App $script:app | Out-Null
        Start-Sleep -Seconds 1
        # Focus back to the agent tab (first tab) so IT is the one moved.
        Set-WtWindowForeground -App $script:app | Out-Null
        Send-WtWindowKey -App $script:app -Vk 0x31 -Ctrl -Alt | Out-Null   # Ctrl+Alt+1 -> first tab
        Start-Sleep -Milliseconds 800

        # Move the active (agent) tab to a new window via the command palette. Open the palette, filter
        # to the move command, then winapp-INVOKE the list item directly (InvokePattern) rather than
        # pressing Enter — Enter depends on filter+selection timing and intermittently runs nothing,
        # whereas invoking the item by name is deterministic. Retry the palette open (foreground can
        # miss), re-checking for a new COM window before each attempt.
        $wins0 = @(Get-WtWindows -App $script:app).window_id
        $sourceHwnds = @(Get-WtWindowHwnds -App $script:app |
            Where-Object { [int]$_.pid -eq [int]$script:app.Pid } |
            ForEach-Object { [string]$_.hwnd })
        $newWin = $null
        for ($a = 0; $a -lt 3 -and -not $newWin; $a++) {
            Set-WtWindowForeground -App $script:app | Out-Null
            Send-WtWindowKey -App $script:app -Vk 0x50 -Ctrl -Shift | Out-Null   # Ctrl+Shift+P
            $palOpen = Test-Until -TimeoutSec 6 -IntervalSec 0.5 -Condition { Test-CommandPaletteOpen -App $script:app }
            if (-not $palOpen) { continue }
            Set-UiValue -App $script:app -Selector '_searchBox' -Value 'Move tab to a new window' | Out-Null
            Start-Sleep -Milliseconds 1000
            # Invoke the palette list item DIRECTLY via the winapp exe (not Invoke-UiElement, whose
            # Wait-UiElement pre-check + selector resolution can target the non-invokable TextBlock
            # match instead of the invokable ListItem). A direct `winapp ui invoke <name> -w <hwnd>`
            # reliably fires the ListItem's InvokePattern.
            $env:WINAPP_CLI_TELEMETRY_OPTOUT = '1'
            & winapp ui invoke 'Move tab to a new window' -w ([string]$script:app.Hwnd) 2>&1 | Out-Null
            # Poll for the new window in the OUTER scope — assigning $newWin inside a Test-Until
            # condition scriptblock would NOT propagate out (PowerShell scoping), so detect here.
            for ($p = 0; $p -lt 8 -and -not $newWin; $p++) {
                Start-Sleep -Seconds 1
                $newWin = (@(Get-WtWindows -App $script:app).window_id | Where-Object { $_ -notin $wins0 }) | Select-Object -First 1
            }
        }
        if (-not $newWin -and -not (Test-WtWindowKeyFocusable -App $script:app)) { Set-ItResult -Skipped -Because 'foreground precondition for the command palette'; return }
        $newWin | Should -Not -BeNullOrEmpty -Because 'moving a tab to a new window must create a new COM window'
        $script:movedWin = $newWin
        $script:movedHwnd = Wait-Until -TimeoutSec 15 -IntervalSec 1 -Quiet -Because 'moved WT window HWND' -Condition {
            Get-WtWindowHwnds -App $script:app |
                Where-Object {
                    [int]$_.pid -eq [int]$script:app.Pid -and
                    [string]$_.hwnd -notin $sourceHwnds
                } |
                Select-Object -First 1 -ExpandProperty hwnd
        }
        (Get-ItLogText -App $script:app -Name 'wta-main_master.log' -SinceStart) |
            Should -Not -Match 'closed ACP session resolved from destroyed tab' `
            -Because 'moving a tab to another window must preserve, not close, its ACP session'

        # Chat preserved: the pinned agent session still carries the marker after the move.
        (Test-Until -TimeoutSec 15 -IntervalSec 1 -Condition { (Get-WtCapture -App $script:app -SessionId $script:agentSid -MaxLines 40) -match $marker }) |
            Should -BeTrue -Because 'the agent chat history must survive moving the tab to a new window'
    }

    It 'Move tab to new window preserves session routing (the moved agent still answers a prompt)' {
        if (-not $script:agentSid) { Set-ItResult -Skipped -Because 'depends on the move case having pinned the agent session (previous case skipped)'; return }
        $sid = $script:agentSid
        # Moving can finish while the seed turn is still running. Enter during
        # that turn need not submit another prompt; this case tests routing, not queuing.
        Wait-MultiWindowSeedTurn -App $script:app -AcpSessionId $script:agentSession.AcpSessionId
        # Send a fresh prompt directly to the moved agent pane by its pinned session id (routing is
        # window-agnostic; the jsonl resolver would pick another tab's pre-warmed pane). If routing
        # survived the window move, the moved agent receives it and answers.
        Clear-AgentInput -App $script:app -PaneSessionId $sid | Out-Null
        Invoke-WtCli -App $script:app -Arguments @('send-keys', '--raw', '-t', $sid, '--', 'What is 7 plus 2? Reply with only the number.') | Out-Null
        Start-Sleep -Milliseconds 300
        Invoke-WtCli -App $script:app -Arguments @('send-keys', '-t', $sid, '--', 'Enter') | Out-Null
        $answered = Test-Until -TimeoutSec 50 -IntervalSec 2 -Condition { (Get-WtCapture -App $script:app -SessionId $sid -MaxLines 60) -match '\b9\b' }
        $answered | Should -BeTrue -Because 'session routing must survive the window move — the moved agent answers a new prompt'
    }

    It 'Close source window is safe (closing the original window leaves the moved window + agent pane alive)' {
        if (-not $script:movedWin) { Set-ItResult -Skipped -Because 'depends on the move having produced a new window (previous case skipped)'; return }
        $moved = $script:movedWin
        # The SOURCE window is the one that is NOT the moved window and still exists.
        $wins = @(Get-WtWindows -App $script:app)
        $srcWin = ($wins.window_id | Where-Object { $_ -ne $moved -and "$_" -eq "$($script:app.WindowId)" }) | Select-Object -First 1
        if (-not $srcWin) { $srcWin = ($wins.window_id | Where-Object { $_ -ne $moved }) | Select-Object -First 1 }
        $srcWin | Should -Not -BeNullOrEmpty -Because 'the source window must still exist before we close it'

        # Close the source window by killing every pane in it (last tab closing closes the window).
        foreach ($t in @(Get-WtTabs -App $script:app -WindowId ([string]$srcWin))) {
            foreach ($p in @(Get-WtPanes -App $script:app -WindowId ([string]$srcWin) -TabId ([string]$t.tab_id))) {
                try { Close-WtPane -App $script:app -SessionId $p.session_id } catch { }
            }
        }

        # The moved window must still be present and its agent pane still readable (chat intact).
        (Test-Until -TimeoutSec 12 -IntervalSec 1 -Condition { @(Get-WtWindows -App $script:app).window_id -contains $moved }) |
            Should -BeTrue -Because 'closing the source window must NOT take down the moved window'
        # The moved window's agent pane must remain alive (capture by the pinned session id). Retry:
        # a capture can transiently fail while the source window is tearing down.
        (Test-Until -TimeoutSec 12 -IntervalSec 1 -Condition {
                -not [string]::IsNullOrWhiteSpace((Get-WtCapture -App $script:app -SessionId $script:agentSid -MaxLines 40))
            }) | Should -BeTrue -Because 'the moved window''s agent pane must remain alive after the source window closes'
    }
}

Describe 'Feature: agent tab undock and redock lifecycle' -Tag 'Feature' -Skip:(-not $script:Ready) {
    BeforeAll {
        Import-Module (Join-Path $PSScriptRoot '..\ItE2E\ItE2E.psd1') -Force
        $script:redockApp = Start-Terminal -Package (Get-ItTestPackage) -PassFre $true -Settings @{ acpAgent = 'copilot'; showAgentBottomBar = $true }
        Set-WtSetting -App $script:redockApp -Key 'actions' -Value @(
            @{ name = 'IT E2E redock agent tab'; command = @{ action = 'moveTab'; window = [string]$script:redockApp.WindowId } }
        ) | Out-Null
    }
    AfterAll { if ($script:redockApp) { Stop-Terminal -App $script:redockApp } }

    It 'Move tab back to source window preserves the same ACP session' {
        if (-not (Test-WtWindowKeyFocusable -App $script:redockApp)) {
            Set-ItResult -Skipped -Because 'WT window cannot take foreground for the command palette'
            return
        }

        $originalShell = Get-ActivePane -App $script:redockApp
        Open-AgentPane -App $script:redockApp | Out-Null
        Wait-AgentReady -App $script:redockApp -TimeoutSec 90 | Should -BeTrue
        $originalSession = Get-AgentPaneSession -App $script:redockApp
        $agentSid = $originalSession.PaneSessionId
        $agentSid | Should -Not -BeNullOrEmpty
        $originalSession.AcpSessionId | Should -Not -BeNullOrEmpty
        $marker = "REDOCK$(Get-Random -Maximum 999999)"
        Initialize-LogOffsets -App $script:redockApp | Out-Null
        Send-AgentPrompt -App $script:redockApp -Text "Remember the token $marker. Reply OK." | Out-Null
        (Test-Until -TimeoutSec 20 -IntervalSec 1 -Condition {
            (Get-AgentPaneText -App $script:redockApp -PaneSessionId $agentSid -MaxLines 60) -match $marker
        }) | Should -BeTrue -Because 'the chat marker must exist before undocking'
        New-WtTab -App $script:redockApp -Title 'redock-source-survivor' | Out-Null
        Send-WtWindowKey -App $script:redockApp -Vk 0x31 -Ctrl -Alt -RequireForeground | Out-Null
        Start-Sleep -Milliseconds 800

        $sourceWindows = @(Get-WtWindows -App $script:redockApp).window_id
        $sourceHwnds = @(Get-WtWindowHwnds -App $script:redockApp |
            Where-Object { [int]$_.pid -eq [int]$script:redockApp.Pid } |
            ForEach-Object { [string]$_.hwnd })
        Send-WtWindowKey -App $script:redockApp -Vk 0x50 -Ctrl -Shift -RequireForeground | Out-Null
        (Test-Until -TimeoutSec 8 -IntervalSec 0.5 -Condition {
            Test-CommandPaletteOpen -App $script:redockApp
        }) | Should -BeTrue
        Set-UiValue -App $script:redockApp -Selector '_searchBox' -Value 'Move tab to a new window' | Out-Null
        Start-Sleep -Milliseconds 1000
        $env:WINAPP_CLI_TELEMETRY_OPTOUT = '1'
        & winapp ui invoke 'Move tab to a new window' -w ([string]$script:redockApp.Hwnd) 2>&1 | Out-Null

        $temporaryWindow = Wait-Until -TimeoutSec 15 -IntervalSec 1 -Quiet -Because 'temporary undock window' -Condition {
            @(Get-WtWindows -App $script:redockApp).window_id |
                Where-Object { $_ -notin $sourceWindows } |
                Select-Object -First 1
        }
        $temporaryWindow | Should -Not -BeNullOrEmpty
        $temporaryHwnd = Wait-Until -TimeoutSec 15 -IntervalSec 1 -Quiet -Because 'temporary undock HWND' -Condition {
            Get-WtWindowHwnds -App $script:redockApp |
                Where-Object {
                    [int]$_.pid -eq [int]$script:redockApp.Pid -and
                    [string]$_.hwnd -notin $sourceHwnds
                } |
                Select-Object -First 1 -ExpandProperty hwnd
        }
        $temporaryHwnd | Should -Not -BeNullOrEmpty

        $temporaryApp = $script:redockApp.PSObject.Copy()
        $temporaryApp.Hwnd = $temporaryHwnd
        $temporaryApp.WindowId = [string]$temporaryWindow
        Wait-UiElement -App $temporaryApp -Selector 'AgentToggleButton' -TimeoutSec 15 | Out-Null
        if (-not (Test-WtWindowKeyFocusable -App $temporaryApp)) {
            Set-ItResult -Skipped -Because 'temporary undock window cannot take foreground for redock'
            return
        }

        Set-WtPaneFocus -App $temporaryApp -SessionId $originalShell.session_id
        Send-WtWindowKey -App $temporaryApp -Vk 0x50 -Ctrl -Shift -RequireForeground | Out-Null
        (Test-Until -TimeoutSec 8 -IntervalSec 0.5 -Condition {
            Test-CommandPaletteOpen -App $temporaryApp
        }) | Should -BeTrue
        Set-UiValue -App $temporaryApp -Selector '_searchBox' -Value 'IT E2E redock agent tab' | Out-Null
        Wait-UiElement -App $temporaryApp -Selector 'IT E2E redock agent tab' -TimeoutSec 10 | Out-Null
        & winapp ui invoke 'IT E2E redock agent tab' -w ([string]$temporaryApp.Hwnd) 2>&1 | Out-Null
        $LASTEXITCODE | Should -Be 0

        $redockedWindow = Wait-Until -TimeoutSec 15 -IntervalSec 1 -Quiet -Because 'agent pane redocked into a source window' -Condition {
            foreach ($windowId in $sourceWindows) {
                # list-panes lists ordinary shells, not AgentPaneContent.
                $paneIds = @(Get-WtPanes -App $script:redockApp -WindowId $windowId | ForEach-Object session_id)
                if ($paneIds -contains $originalShell.session_id) { return $windowId }
            }
        }
        $redockedWindow | Should -Not -BeNullOrEmpty -Because 'the move action must transfer the original agent pane before window-close behavior can be evaluated'
        (Test-Until -TimeoutSec 15 -IntervalSec 1 -Condition {
            @(Get-WtWindows -App $script:redockApp).window_id -notcontains $temporaryWindow
        }) | Should -BeTrue -Because 'redocking the only tab should close the temporary window'
        (Get-ItLogText -App $script:redockApp -Name 'wta-main_master.log' -SinceStart) |
            Should -Not -Match 'closed ACP session resolved from destroyed tab|closed helper-owned ACP session' `
            -Because 'undock and redock are migrations, not ACP teardown'
        $redockedSession = Get-AgentPaneSession -App $script:redockApp -PaneSessionId $agentSid
        $redockedSession.AcpSessionId | Should -Be $originalSession.AcpSessionId `
            -Because 'redocking must preserve the same ACP conversation'
        (Test-Until -TimeoutSec 15 -IntervalSec 1 -Condition {
            (Get-AgentPaneText -App $script:redockApp -PaneSessionId $agentSid -MaxLines 60) -match $marker
        }) | Should -BeTrue -Because 'the same chat history must survive redocking'
        Wait-MultiWindowSeedTurn -App $script:redockApp -AcpSessionId $originalSession.AcpSessionId
        Clear-AgentInput -App $script:redockApp -PaneSessionId $agentSid | Out-Null
        Send-AgentPrompt -App $script:redockApp -PaneSessionId $agentSid -Text 'What is 6 plus 7? Reply with only the number.' | Out-Null
        Assert-AgentPaneText -App $script:redockApp -PaneSessionId $agentSid -Pattern '\b13\b' -TimeoutSec 60
    }
}
