#Requires -Modules @{ ModuleName='Pester'; ModuleVersion='5.0.0' }

Describe 'Feature: custom ACP picker' -Tag 'Feature', 'CustomAgentPicker' {
    BeforeAll {
        Import-Module (Join-Path $PSScriptRoot '..\ItE2E\ItE2E.psd1') -Force
        if ((Get-ItTestPackage) -ne 'Dev') { throw 'Custom agent picker requires Dev.' }
        $fixture = (Resolve-Path (Join-Path $PSScriptRoot '..\fixtures\Mock-AcpInteractionAgent.ps1')).Path
        $script:logs = @{}
        $script:gate = Join-Path $TestDrive 'pause-close'
        $commands = foreach ($name in 'pwsh', 'cmd') {
            $script:logs[$name] = Join-Path $TestDrive "$name fixture.log"
            if ($name -eq 'pwsh') {
                '"{0}" -NoProfile -NonInteractive -File "{1}" -LogPath "{2}" -CloseGate "{3}"' -f (Get-Command pwsh.exe).Source, $fixture, $script:logs[$name], $script:gate
                continue
            }
            $call = "& '$($fixture.Replace("'","''"))' -LogPath '$($script:logs[$name].Replace("'","''"))'"
            $encoded = [Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes($call))
            "cmd.exe /d /c pwsh.exe -NoProfile -NonInteractive -EncodedCommand $encoded"
        }
        $script:catalog = $commands
        $profile = [guid]::NewGuid().ToString('B')
        $script:app = Start-Terminal -Package Dev -PassFre $true -Settings @{
            acpAgent = 'custom:PWSH'; acpCustomCommand = $commands[0]; acpCustomCommands = $commands
            showTokenUsageAndCost = $true
            agentSessionManagementEnabled = $false; autoErrorDetectionEnabled = $false; autoFixEnabled = $false
            firstWindowPreference = 'defaultProfile'; defaultProfile = $profile; startupActions = ''
            agentPanePosition = 'right'; tabLayout = 'horizontal'
            'warning.confirmOnClose' = 'never'; language = 'en-US'
            profiles = @{ list = @(@{ guid = $profile; name = 'Picker test'; commandline = 'cmd.exe /d' }) }
        } -State @{ persistedWindowLayouts = @(); persistedWorkspaces = @{} }
        function Open-AgentSettings {
            if (!(Test-UiElementExists -App $script:app -Selector AIAgentsNavItem -TimeoutSec 1)) {
                Invoke-UiElement -App $script:app -Selector TogglePaneButton | Out-Null
            }
            Invoke-SettingsNav -App $script:app -NavItem AIAgentsNavItem
        }
        function Assert-FixtureSession([string]$Name, $Pane) {
            $expected = "|session/new|$($Pane.AcpSessionId)|"
            Wait-Until -TimeoutSec 30 -Because "the $Name fixture must own a conversation, not only history discovery" -Condition {
                (Test-Path $script:logs[$Name]) -and
                    (Select-String -LiteralPath $script:logs[$Name] -SimpleMatch $expected -Quiet)
            } | Out-Null
        }
    }
    AfterAll {
        if ($script:app) {
            Stop-Terminal -App $script:app -RestoreSettings $false
            Wait-Until -TimeoutSec 20 -Because 'Dev package processes to exit' -Condition {
                -not @(Get-WtProcessesForApp -App $script:app -IncludePackageExecutables).Count
            } | Out-Null
            Assert-WtPackageInactive -App $script:app
            Restore-WtConfig -App $script:app
        }
    }
    It 'Custom ACP picker switches only the selected tab' {
        Open-AgentPane -App $script:app | Out-Null
        $sibling = Wait-NewAgentPaneSession -App $script:app -TimeoutSec 30
        Assert-FixtureSession pwsh $sibling
        $master = Get-WtaMasterPipe -App $script:app -IncludeIdentity
        New-WtTab -App $script:app -Command 'cmd.exe /d' -Title 'Picker target' | Out-Null
        $listener = Start-WtEventListener -App $script:app -WaitForReady
        try {
            Open-AgentPane -App $script:app | Out-Null
            $offered = Wait-WtEvent -Listener $listener -TimeoutSec 20 -Predicate {
                $_.method -eq 'agent_config_changed' -and $_.params.tab_id -and $_.params.custom_acp_revisions.'custom:cmd'
            }
        } finally {
            Stop-WtEventListener -Listener $listener
        }
        $pane = Wait-NewAgentPaneSession -App $script:app -ExcludePaneSessionId $sibling.PaneSessionId -TimeoutSec 30
        Assert-FixtureSession pwsh $pane
        $owner = $offered.params.tab_id
        (Get-AgentPaneSession -App $script:app -TabId $owner).PaneSessionId | Should -Be $pane.PaneSessionId
        Invoke-AgentMenuItem -App $script:app -PaneSessionId $pane.PaneSessionId -Name '/agent' | Out-Null
        Assert-AgentPaneText -App $script:app -PaneSessionId $pane.PaneSessionId -Pattern 'custom:cmd' -TimeoutSec 15
        $changed = $script:catalog[1].Replace('/d /c', '/d /q /c')
        Set-WtSetting -App $script:app -Key acpCustomCommands -Value @($script:catalog[0], $changed) | Out-Null
        Wait-Until -TimeoutSec 15 -Because 'changing the command under the same ID dismisses the old picker' -Condition {
            (Get-AgentPaneText -App $script:app -PaneSessionId $pane.PaneSessionId) -notmatch 'custom:cmd'
        } | Out-Null
        # Replay a selection that was in flight when Settings replaced its command.
        $event = @{ type = 'event'; method = 'switch_agent'; params = @{
            window_id = $offered.params.window_id; tab_id = $owner; agent_source = 'host'
            agent_id = 'custom:cmd'; custom_acp_revision = $offered.params.custom_acp_revisions.'custom:cmd'
        } } | ConvertTo-Json -Compress
        Invoke-WtCli -App $script:app -Arguments @('publish', '--existing-only', $event) | Out-Null
        Assert-AgentPaneText -App $script:app -PaneSessionId $pane.PaneSessionId -Pattern 'type\s+/agent' -TimeoutSec 15
        (Get-AgentPaneText -App $script:app -PaneSessionId $sibling.PaneSessionId) | Should -Not -Match 'type\s+/agent'
        (Get-AgentPaneSession -App $script:app -PaneSessionId $pane.PaneSessionId).AcpSessionId | Should -Be $pane.AcpSessionId
        Invoke-AgentMenuItem -App $script:app -PaneSessionId $pane.PaneSessionId -Name '/agent' | Out-Null
        Assert-AgentPaneText -App $script:app -PaneSessionId $pane.PaneSessionId -Pattern '(?s)Select agent.*custom:cmd' -TimeoutSec 15
        # Host entries are sorted by ID; cmd is immediately above the current pwsh.
        Send-AgentKey -App $script:app -PaneSessionId $pane.PaneSessionId -Key Up | Out-Null
        Send-AgentKey -App $script:app -PaneSessionId $pane.PaneSessionId -Key Enter | Out-Null
        $target = Wait-NewAgentPaneSession -App $script:app -ExcludePaneSessionId @($sibling.PaneSessionId, $pane.PaneSessionId) -TimeoutSec 30
        Assert-FixtureSession cmd $target
        Send-AgentPrompt -App $script:app -PaneSessionId $target.PaneSessionId -Text '/agent custom:pwsh' | Out-Null
        $back = Wait-NewAgentPaneSession -App $script:app -ExcludePaneSessionId @($sibling.PaneSessionId, $target.PaneSessionId, $pane.PaneSessionId) -TimeoutSec 30
        Assert-FixtureSession pwsh $back
        ($back.AcpSessionId -split '-')[1] | Should -Be ($sibling.AcpSessionId -split '-')[1] -Because 'the explicit and default selections must share the same fixture process'
        $back.AcpSessionId | Should -Not -Be $pane.AcpSessionId
        Send-AgentPrompt -App $script:app -PaneSessionId $back.PaneSessionId -Text '/agent custom:cmd' | Out-Null
        $target = Wait-NewAgentPaneSession -App $script:app -ExcludePaneSessionId @($sibling.PaneSessionId, $back.PaneSessionId, $target.PaneSessionId)
        Assert-FixtureSession cmd $target
        Invoke-AgentMenuItem -App $script:app -PaneSessionId $sibling.PaneSessionId -Name '/agent' | Out-Null
        Assert-AgentPaneText -App $script:app -PaneSessionId $sibling.PaneSessionId -Pattern 'custom:cmd' -TimeoutSec 15
        Set-WtSetting -App $script:app -Key 'acpCustomCommands' -Value @() | Out-Null
        Wait-Until -TimeoutSec 15 -Because 'catalog removal dismisses the stale picker' -Condition {
            (Get-AgentPaneText -App $script:app -PaneSessionId $sibling.PaneSessionId) -notmatch 'custom:cmd'
        } | Out-Null
        Invoke-AgentMenuItem -App $script:app -PaneSessionId $sibling.PaneSessionId -Name '/agent' | Out-Null
        Assert-AgentPaneText -App $script:app -PaneSessionId $sibling.PaneSessionId -Pattern 'custom:pwsh' -TimeoutSec 15
        (Get-AgentPaneText -App $script:app -PaneSessionId $sibling.PaneSessionId) | Should -Not -Match 'custom:cmd'
        Send-AgentKey -App $script:app -PaneSessionId $sibling.PaneSessionId -Key Escape | Out-Null
        Invoke-WtCli -App $script:app -Arguments @('publish', '--existing-only', $event) | Out-Null
        Assert-AgentPaneText -App $script:app -PaneSessionId $target.PaneSessionId -Pattern 'type\s+/agent' -TimeoutSec 15
        (Get-AgentPaneSession -App $script:app -PaneSessionId $target.PaneSessionId).AcpSessionId | Should -Be $target.AcpSessionId
        Close-WtPane -App $script:app -SessionId $target.PaneSessionId
        Wait-Until -TimeoutSec 15 -Because 'the stale agent pane closes' -Condition {
            -not (Get-AgentPaneSession -App $script:app -PaneSessionId $target.PaneSessionId)
        } | Out-Null
        Invoke-UiElement -App $script:app -Selector 'AgentToggleButton' | Out-Null
        Invoke-UiElement -App $script:app -Selector 'Restore default agent' | Out-Null
        $reset = Wait-NewAgentPaneSession -App $script:app -ExcludePaneSessionId $sibling.PaneSessionId
        Assert-FixtureSession pwsh $reset
        $reset.AcpSessionId | Should -Not -Be $back.AcpSessionId
        (Get-AgentPaneSession -App $script:app -PaneSessionId $sibling.PaneSessionId).AcpSessionId | Should -Be $sibling.AcpSessionId
        Assert-Setting -App $script:app -Key 'acpAgent' -Value 'custom:PWSH'
        $after = Get-WtaMasterPipe -App $script:app -IncludeIdentity
        $after.Pipe | Should -Be $master.Pipe
        $after.ProcessId | Should -Be $master.ProcessId
        $after.CreationDate | Should -Be $master.CreationDate
    }
    It 'Removing a replacement during retirement allows selecting <Choice> without auto-connecting' -ForEach @(
        @{ Choice = 'pwsh' }
        @{ Choice = 'cmd' }
    ) {
        Set-WtSetting -App $script:app -Key acpCustomCommands -Value $script:catalog | Out-Null
        $existing = @(Get-AgentPaneSessions -App $script:app | ForEach-Object PaneSessionId)
        New-WtTab -App $script:app -Command 'cmd.exe /d' -Title 'Switch race' | Out-Null
        Open-AgentPane -App $script:app | Out-Null
        $original = Wait-NewAgentPaneSession -App $script:app -ExcludePaneSessionId $existing -TimeoutSec 30
        Assert-FixtureSession pwsh $original
        $priorPanes = @(Get-AgentPaneSessions -App $script:app | ForEach-Object PaneSessionId)
        $before = Get-ItLogText -App $script:app -Name 'wta-main_helper-*.log' -SinceStart
        New-Item -ItemType File -Path $script:gate | Out-Null
        try {
            Send-AgentPrompt -App $script:app -PaneSessionId $original.PaneSessionId -Text '/agent custom:cmd' | Out-Null
            Wait-Until -TimeoutSec 8 -Because 'the old session is closing' -Condition {
                Select-String -LiteralPath $script:logs.pwsh -SimpleMatch "|session/close|$($original.AcpSessionId)" -Quiet
            } | Out-Null
            Set-WtSetting -App $script:app -Key acpCustomCommands -Value @() | Out-Null
            Wait-Until -TimeoutSec 8 -Because 'the host applied the removal before retirement completes' -Condition {
                $catalog = Invoke-WtCli -App $script:app -Arguments @('get-settings', '--custom-acp-commands')
                $catalog.'custom:pwsh' -and !$catalog.'custom:cmd'
            } | Out-Null
        } finally {
            Remove-Item -LiteralPath $script:gate
        }
        # Setup has no ACP session yet, so use the helper's WT_SESSION instead of the conversation index.
        $recovery = Wait-Until -TimeoutSec 20 -Because 'the replacement helper offers Select agent' -Condition {
            $logs = Get-ItLogText -App $script:app -Name 'wta-main_helper-*.log' -SinceStart
            foreach ($match in [regex]::Matches($logs, 'seeded app_state.pane_id from WT_SESSION.*?pane_id=([a-fA-F0-9-]{36})')) {
                $id = $match.Groups[1].Value
                if (!$before.Contains($id) -and (Get-WtCapture -App $script:app -SessionId $id) -match 'Select agent') { return $id }
            }
        }
        Get-AgentPaneSession -App $script:app -PaneSessionId $recovery | Should -BeNullOrEmpty
        (Get-WtCapture -App $script:app -SessionId $recovery) | Should -Match 'custom\s+agent\s+changed'
        if ($Choice -eq 'pwsh') {
            $old = @(Get-WtWindows -App $script:app).window_id
            Send-WtWindowKey -App $script:app -Vk 0x50 -Ctrl -Shift | Out-Null
            Wait-Until -TimeoutSec 10 -Because 'command palette to open' -Condition { Test-CommandPaletteOpen -App $script:app } | Out-Null
            Set-UiValue -App $script:app -Selector '_searchBox' -Value 'Move tab to a new window' | Out-Null
            Start-Sleep -Milliseconds 1000
            & winapp ui invoke 'Move tab to a new window' -w ([string]$script:app.Hwnd) | Out-Null
            Wait-Until -TimeoutSec 15 -Because 'recovery tab moved' -Condition {
                @(Get-WtWindows -App $script:app).window_id | Where-Object { $_ -notin $old }
            } | Out-Null
        }
        if ($Choice -eq 'cmd') {
            Set-WtSetting -App $script:app -Key acpCustomCommands -Value $script:catalog | Out-Null
            Start-Sleep -Seconds 2
        }
        Send-AgentKey -App $script:app -PaneSessionId $recovery -Key Enter | Out-Null
        Wait-Until -TimeoutSec 10 -Because 'the picker lists the requested agent' -Condition {
            (Get-WtCapture -App $script:app -SessionId $recovery) -match "custom:$Choice"
        } | Out-Null
        # A restored cmd is preselected; otherwise pwsh is the last Host entry.
        if ($Choice -eq 'pwsh') {
            Send-AgentKey -App $script:app -PaneSessionId $recovery -Key Down -Count 8 | Out-Null
        }
        Send-AgentKey -App $script:app -PaneSessionId $recovery -Key Enter | Out-Null
        $resumed = Wait-NewAgentPaneSession -App $script:app -ExcludePaneSessionId $priorPanes
        Assert-FixtureSession $Choice $resumed
        $resumed.AcpSessionId | Should -Not -Be $original.AcpSessionId
    }
    It 'Keeps a removed provider alive until its last disconnected helper finishes closing' {
        $log = Join-Path $TestDrive 'disconnect.log'
        $gate = Join-Path $TestDrive 'pause-disconnect'
        $replacementLog = Join-Path $TestDrive 'replacement.log'
        $command, $replacement = foreach ($path in $log, $replacementLog) {
            $call = "& '$($fixture.Replace("'","''"))' -LogPath '$($path.Replace("'","''"))' -CloseGate '$($gate.Replace("'","''"))'"
            $encoded = [Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes($call))
            "cmd.exe /d /c pwsh.exe -NoProfile -NonInteractive -EncodedCommand $encoded"
        }
        Set-WtSetting -App $script:app -Key acpCustomCommands -Value @($command) | Out-Null
        $prior = @(Get-AgentPaneSessions -App $script:app | ForEach-Object PaneSessionId)
        New-WtTab -App $script:app -Command 'cmd.exe /d' -Title 'Disconnect cleanup' | Out-Null
        Open-AgentPane -App $script:app | Out-Null
        $pane = Wait-NewAgentPaneSession -App $script:app -ExcludePaneSessionId $prior
        Assert-FixtureSession pwsh $pane
        Send-AgentPrompt -App $script:app -PaneSessionId $pane.PaneSessionId -Text '/agent custom:cmd' | Out-Null
        $target = Wait-Until -TimeoutSec 30 -Because 'the dedicated fixture owns the new session' -Condition {
            if (Test-Path $log) {
                Get-AgentPaneSessions -App $script:app | Where-Object {
                    Select-String -LiteralPath $log -SimpleMatch "|session/new|$($_.AcpSessionId)|" -Quiet
                } | Select-Object -First 1
            }
        }
        $provider = Get-Process -Id ([int]($target.AcpSessionId -split '-')[1])
        $helper = Get-CimInstance Win32_Process -Filter "ProcessId=$($target.HelperProcessId)"
        if ($helper.ExecutablePath -ne $script:app.WtaPath -or $helper.CommandLine -notmatch '--connect-master') {
            throw 'Expected the Dev helper for the disconnect fixture'
        }
        New-Item -ItemType File -Path $gate | Out-Null
        try {
            Stop-Process -Id $helper.ProcessId -ErrorAction Stop
            Wait-Until -TimeoutSec 8 -Because 'master is closing the disconnected session' -Condition {
                Select-String -LiteralPath $log -SimpleMatch "|session/close|$($target.AcpSessionId)" -Quiet
            } | Out-Null
            # Discovery of the replacement proves master processed the change, not just the host.
            Set-WtSetting -App $script:app -Key acpCustomCommands -Value @($replacement) | Out-Null
            Wait-Until -TimeoutSec 8 -Because 'master discovered the replacement while the old provider is closing' -Condition {
                (Test-Path $replacementLog) -and (Select-String -LiteralPath $replacementLog -SimpleMatch '|initialize' -Quiet)
            } | Out-Null
            $provider.HasExited | Should -BeFalse -Because 'session/close is still pending'
        } finally {
            Remove-Item -LiteralPath $gate
        }
        $provider.WaitForExit(15000) | Should -BeTrue -Because 'no helper needs the removed provider after cleanup'
    }
    It 'Retires a discovery process removed while initialize is pending' {
        $gate = Join-Path $TestDrive 'pause-init'
        $log = Join-Path $TestDrive 'pending.log'
        $fixture = (Resolve-Path (Join-Path $PSScriptRoot '..\fixtures\Mock-AcpInteractionAgent.ps1')).Path
        $call = "& '$fixture' -LogPath '$log' -InitializeGate '$gate'"
        $encoded = [Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes($call))
        New-Item -ItemType File -Path $gate | Out-Null
        try {
            Set-WtSetting -App $script:app -Key acpCustomCommands -Value @("cmd.exe /d /c pwsh.exe -NoProfile -NonInteractive -EncodedCommand $encoded") | Out-Null
            Wait-Until -TimeoutSec 20 -Because 'discovery starts the agent' -Condition {
                (Test-Path $log) -and (Select-String -LiteralPath $log -SimpleMatch '|initialize' -Quiet)
            } | Out-Null
            $fixturePid = [int]((Get-Content $log -First 1) -split '\|')[0]
            $process = Get-Process -Id $fixturePid
            Set-WtSetting -App $script:app -Key acpCustomCommands -Value @() | Out-Null
            Start-Sleep -Seconds 8
        } finally {
            Remove-Item -LiteralPath $gate
        }
        $process.WaitForExit(15000) | Should -BeTrue
    }
    It 'Rejects a removed picker selection while its agent is initializing' {
        $gate = Join-Path $TestDrive 'pause-selection'
        $log = Join-Path $TestDrive 'selection.log'
        $call = "& '$($fixture.Replace("'","''"))' -LogPath '$($log.Replace("'","''"))' -InitializeGate '$($gate.Replace("'","''"))'"
        $encoded = [Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes($call))
        $command = "cmd.exe /d /c pwsh.exe -NoProfile -NonInteractive -EncodedCommand $encoded"
        $prior = @(Get-AgentPaneSessions -App $script:app | ForEach-Object PaneSessionId)
        New-WtTab -App $script:app -Command 'cmd.exe /d' -Title 'Pending selection' | Out-Null
        Open-AgentPane -App $script:app | Out-Null
        $pane = Wait-NewAgentPaneSession -App $script:app -ExcludePaneSessionId $prior
        Assert-FixtureSession pwsh $pane
        New-Item -ItemType File -Path $gate | Out-Null
        try {
            Set-WtSetting -App $script:app -Key acpCustomCommands -Value @($command) | Out-Null
            Wait-Until -TimeoutSec 20 -Because 'target initialize is pending' -Condition {
                (Test-Path $log) -and (Select-String -LiteralPath $log -SimpleMatch '|initialize' -Quiet)
            } | Out-Null
            $pendingProcess = Get-Process -Id ([int]((Get-Content $log -First 1) -split '\|')[0])
            $before = Get-ItLogText -App $script:app -Name 'wta-main_helper-*.log' -SinceStart
            Send-AgentPrompt -App $script:app -PaneSessionId $pane.PaneSessionId -Text '/agent custom:cmd' | Out-Null
            $pending = Wait-Until -TimeoutSec 20 -Because 'the replacement helper starts' -Condition {
                $logs = Get-ItLogText -App $script:app -Name 'wta-main_helper-*.log' -SinceStart
                foreach ($match in [regex]::Matches($logs, 'seeded app_state.pane_id from WT_SESSION.*?pane_id=([a-fA-F0-9-]{36})')) {
                    $id = $match.Groups[1].Value
                    if (!$before.Contains($id)) { return $id }
                }
            }
            Set-WtSetting -App $script:app -Key acpCustomCommands -Value @() | Out-Null
            Wait-Until -TimeoutSec 10 -Because 'the applied catalog drops the pending command' -Condition {
                !(Invoke-WtCli -App $script:app -Arguments @('get-settings', '--custom-acp-commands')).'custom:cmd'
            } | Out-Null
        } finally {
            Remove-Item -LiteralPath $gate
        }
        Wait-Until -TimeoutSec 20 -Because 'stale initialization returns to agent selection' -Condition {
            (Get-WtCapture -App $script:app -SessionId $pending) -match 'Select agent'
        } | Out-Null
        Select-String -LiteralPath $log -SimpleMatch '|session/new|' -Quiet | Should -BeFalse
        $pendingProcess.WaitForExit(15000) | Should -BeTrue -Because 'the rejected command has no attached tabs'
    }
    It 'Selects a Unicode custom command with a space before the extension' {
        $shim = Join-Path $TestDrive 'Ägent .cmd'
        $script:logs.unicode = Join-Path $TestDrive 'unicode.log'
        $call = "& '$($fixture.Replace("'","''"))' -LogPath '$($script:logs.unicode.Replace("'","''"))'"
        $encoded = [Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes($call))
        Set-Content -LiteralPath $shim -Encoding ascii -Value "@pwsh.exe -NoProfile -NonInteractive -EncodedCommand $encoded"
        $command = "`"$shim`""
        Set-WtSetting -App $script:app -Key acpCustomCommands -Value @($command) | Out-Null
        Wait-Until -TimeoutSec 15 -Because 'the normalized ID preserves the exact command' -Condition {
            (Invoke-WtCli -App $script:app -Arguments @('get-settings', '--custom-acp-commands')).PSObject.Properties |
                Where-Object { $_.Name -ceq 'custom:ägent' -and $_.Value -ceq $command }
        } | Out-Null
        $prior = @(Get-AgentPaneSessions -App $script:app | ForEach-Object PaneSessionId)
        New-WtTab -App $script:app -Command 'cmd.exe /d' -Title 'Unicode picker' | Out-Null
        Open-AgentPane -App $script:app | Out-Null
        $pane = Wait-NewAgentPaneSession -App $script:app -ExcludePaneSessionId $prior
        Assert-FixtureSession pwsh $pane
        Send-AgentPrompt -App $script:app -PaneSessionId $pane.PaneSessionId -Text '/agent custom:Ägent' | Out-Null
        $target = Wait-NewAgentPaneSession -App $script:app -ExcludePaneSessionId ($prior + $pane.PaneSessionId)
        Assert-FixtureSession unicode $target
    }
    It 'Saving an unrelated preference preserves case-conflicting custom commands and legacy priority' {
        $commands = @('picker-fixture-1472 --first', 'PICKER-FIXTURE-1472 --last')
        $legacy = (Get-WtSettingsObject -App $script:app).acpCustomCommand
        Set-WtSetting -App $script:app -Key acpAgent -Value '' | Out-Null
        Set-WtSetting -App $script:app -Key acpCustomCommands -Value $commands | Out-Null
        Open-WtSettings -App $script:app -TimeoutSec 20 | Out-Null
        Open-AgentSettings
        Invoke-UiElement -App $script:app -Selector ShowTokenUsageAndCostToggle | Out-Null
        Invoke-UiElement -App $script:app -Selector SaveButton | Out-Null
        Wait-Until -TimeoutSec 10 -Because 'the unrelated preference was saved' -Condition {
            (Get-WtSettingsObject -App $script:app).showTokenUsageAndCost -eq $false
        } | Out-Null
        $saved = (Get-WtSettingsObject -App $script:app).acpCustomCommands
        foreach ($command in $commands) { ($saved -ccontains $command) | Should -BeTrue -Because $command }
        ($saved -ccontains $legacy -or (Get-WtSettingsObject -App $script:app).acpCustomCommand -ceq $legacy) | Should -BeTrue
        Set-WtSetting -App $script:app -Key acpCustomCommand -Value $commands[0] | Out-Null
        Wait-Until -TimeoutSec 10 -Because 'the singular command wins before saving' -Condition {
            (Invoke-WtCli -App $script:app -Arguments @('get-settings', '--custom-acp-commands')).'custom:picker-fixture-1472' -ceq $commands[0]
        } | Out-Null
        Open-AgentSettings
        Invoke-UiElement -App $script:app -Selector ShowTokenUsageAndCostToggle | Out-Null
        Invoke-UiElement -App $script:app -Selector SaveButton | Out-Null
        Wait-Until -TimeoutSec 10 -Because 'the second save completed' -Condition {
            (Get-WtSettingsObject -App $script:app).showTokenUsageAndCost -eq $true
        } | Out-Null
        $settings = Get-WtSettingsObject -App $script:app
        ($settings.acpCustomCommand -ceq $commands[0] -or $settings.acpCustomCommands[-1] -ceq $commands[0]) | Should -BeTrue
        Set-WtSettings -App $script:app -Settings @{ acpCustomCommands = $commands + $legacy; acpAgent = 'custom:pwsh' } | Out-Null
        Open-AgentSettings
        Invoke-UiElement -App $script:app -Selector ShowTokenUsageAndCostToggle | Out-Null
        Invoke-UiElement -App $script:app -Selector SaveButton | Out-Null
        Wait-Until -TimeoutSec 10 -Because 'an unrelated collision must not leave the default pointing at another command' -Condition {
            (Get-WtSettingsObject -App $script:app).acpCustomCommand -ceq $legacy
        } | Out-Null
        (Invoke-WtCli -App $script:app -Arguments @('get-settings', '--custom-acp-commands')).'custom:picker-fixture-1472' | Should -BeExactly $commands[0]
        Set-WtSettings -App $script:app -Settings @{ acpCustomCommands = $commands; acpCustomCommand = $legacy; acpAgent = 'custom:pwsh' } | Out-Null
        Wait-Until -TimeoutSec 10 -Because 'the legacy agent is available again' -Condition {
            (Invoke-WtCli -App $script:app -Arguments @('get-settings', '--custom-acp-commands')).'custom:pwsh' -ceq $legacy
        } | Out-Null
        Open-AgentSettings
        Invoke-UiElement -App $script:app -Selector AcpAgentComboBox | Out-Null
        Send-WtWindowKey -App $script:app -Vk 0x26 | Out-Null
        Send-WtWindowKey -App $script:app -Vk 0x0D | Out-Null
        Invoke-UiElement -App $script:app -Selector SaveButton | Out-Null
        Wait-Until -TimeoutSec 10 -Because 'switching the default was saved' -Condition {
            (Get-WtSettingsObject -App $script:app).acpAgent -eq 'custom:picker-fixture-1472'
        } | Out-Null
        ((Get-WtSettingsObject -App $script:app).acpCustomCommands -ccontains $legacy) | Should -BeTrue
        Open-AgentSettings
        Invoke-UiElement -App $script:app -Selector AcpAgentComboBox | Out-Null
        Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes
        $root = [Windows.Automation.AutomationElement]::FromHandle([IntPtr][long]$script:app.Hwnd)
        $remove = [Windows.Automation.PropertyCondition]::new(
            [Windows.Automation.AutomationElement]::AutomationIdProperty, 'CustomAgentRemoveButton')
        Wait-Until -TimeoutSec 10 -Because 'both case variants and the legacy command have independent remove buttons' -Condition {
            $root.FindAll([Windows.Automation.TreeScope]::Descendants, $remove).Count -eq 3
        } | Out-Null
        $edit = [Windows.Automation.PropertyCondition]::new(
            [Windows.Automation.AutomationElement]::AutomationIdProperty, 'CustomAgentEditButton')
        $warning = [Windows.Automation.PropertyCondition]::new(
            [Windows.Automation.AutomationElement]::AutomationIdProperty, 'CustomAcpConflictText')
        $root.FindFirst([Windows.Automation.TreeScope]::Descendants, $edit).GetCurrentPattern([Windows.Automation.InvokePattern]::Pattern).Invoke()
        Set-UiValue -App $script:app -Selector CustomAcpCommandBox -Value 'different-fixture --draft' | Out-Null
        $root.FindFirst([Windows.Automation.TreeScope]::Descendants, $warning).Current.Name | Should -Match 'Duplicate agent ID'
        Set-UiValue -App $script:app -Selector CustomAcpCommandBox -Value 'pwsh --duplicate' | Out-Null
        Invoke-UiElement -App $script:app -Selector CustomAcpAgentSaveButton | Out-Null
        $root.FindFirst([Windows.Automation.TreeScope]::Descendants, $warning).Current.Name | Should -Match 'Duplicate agent ID: pwsh'
        Invoke-UiElement -App $script:app -Selector CustomAcpAgentCancelButton | Out-Null
        $root.FindFirst([Windows.Automation.TreeScope]::Descendants, $warning).Current.Name | Should -Match 'Duplicate agent ID: picker-fixture-1472'
        Invoke-UiElement -App $script:app -Selector AcpAgentComboBox | Out-Null
        $buttons = $root.FindAll([Windows.Automation.TreeScope]::Descendants, $remove)
        $buttons[0].GetCurrentPattern([Windows.Automation.InvokePattern]::Pattern).Invoke()
        Send-WtWindowKey -App $script:app -Vk 0x1B | Out-Null
        Invoke-UiElement -App $script:app -Selector SaveButton | Out-Null
        Wait-Until -TimeoutSec 10 -Because 'removing one case variant leaves the other and the legacy command' -Condition {
            $saved = (Get-WtSettingsObject -App $script:app).acpCustomCommands
            $saved.Count -eq 2 -and $saved -ccontains $legacy -and
                (($saved -ccontains $commands[0]) -xor ($saved -ccontains $commands[1]))
        } | Out-Null
    }
}
