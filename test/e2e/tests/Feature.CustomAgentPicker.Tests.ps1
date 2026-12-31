#Requires -Modules @{ ModuleName='Pester'; ModuleVersion='5.0.0' }

BeforeAll {
    # Setup has no ACP session yet, so use the helper's WT_SESSION instead of the conversation index.
    function Wait-SetupPane($App, [string]$Before, [string]$Pattern) {
        Wait-Until -TimeoutSec 30 -Because "the new helper must show $Pattern" -Condition {
            $logs = Get-ItLogText -App $App -Name 'wta-main_helper-*.log' -SinceStart
            foreach ($match in [regex]::Matches($logs, 'seeded app_state.pane_id from WT_SESSION.*?pane_id=([a-fA-F0-9-]{36})')) {
                $id = $match.Groups[1].Value
                if (!$Before.Contains($id) -and (Get-WtCapture -App $App -SessionId $id) -match $Pattern) { return $id }
            }
        }
    }
}

Describe 'Restored custom default' -Tag 'Feature', 'CustomAgentPicker' {
    It 'Restores a removed custom agent split in Setup without loading the saved session' {
        Import-Module (Join-Path $PSScriptRoot '..\ItE2E\ItE2E.psd1') -Force
        if ((Get-ItTestPackage) -ne 'Dev') { throw 'Dev only' }
        $profile = [guid]::NewGuid().ToString('B')
        $state = @{ persistedWindowLayouts = @(@{ tabLayout = @(
            @{ action = 'newTab'; profile = $profile; tabTitle = 'Removed agent' }
            @{ action = 'splitPane'; type = 'agent'; split = 'right'; size = 0.35
               commandline = '"wta.exe" --initial-view sessions --agent-backend host:custom:removed --agent-custom-command "removed --acp" --initial-load-session-id removed-session' }
        ) }); persistedWorkspaces = @{} }
        $app = Start-Terminal -Package Dev -PassFre $true -Settings @{
            firstWindowPreference = 'persistedLayout'; defaultProfile = $profile; startupActions = ''
            agentSessionManagementEnabled = $false; autoErrorDetectionEnabled = $false; autoFixEnabled = $false
            language = 'en-US'; agentPanePosition = 'bottom'
            'warning.confirmOnClose' = 'never'; profiles = @{ list = @(@{ guid = $profile; name = 'Restore'; commandline = 'cmd.exe /d' }) }
        } -State $state
        try {
            (Get-WtTabs -App $app -WindowId $app.WindowId).title | Should -Contain 'Removed agent'
            $pane = Wait-SetupPane $app '' 'Select agent'
            Test-AgentPaneOpen -App $app | Should -BeTrue
            (Get-WtCapture -App $app -SessionId $pane) | Should -Match 'custom\s+agent\s+changed'
            Get-AgentPaneSession -App $app -PaneSessionId $pane | Should -BeNullOrEmpty
        } finally {
            Stop-Terminal -App $app
        }
    }

    It 'Restores a stashed host alias and keeps its process warm alongside a same-ID picker command' {
        Import-Module (Join-Path $PSScriptRoot '..\ItE2E\ItE2E.psd1') -Force
        if ((Get-ItTestPackage) -ne 'Dev') { throw 'Dev only' }
        $fixture = (Resolve-Path (Join-Path $PSScriptRoot '..\fixtures\Mock-AcpInteractionAgent.ps1')).Path
        $log = Join-Path $TestDrive 'restore.log'
        $call = "& '$($fixture.Replace("'","''"))' -LogPath '$($log.Replace("'","''"))'"
        $command = 'pwsh -NoProfile -EncodedCommand ' + [Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes($call))
        $picker = "cmd.exe /d /c pwsh -NoProfile -File `"$fixture`" -LogPath `"$TestDrive\picker.log`""
        $profile = [guid]::NewGuid().ToString('B')
        $state = @{ persistedWindowLayouts = @(@{ tabLayout = @(
            @{ action = 'newTab'; profile = $profile; tabTitle = 'Alias restore' }
            @{ action = 'splitPane'; type = 'agentStashed'; split = 'right'; size = 0.25
               commandline = '"wta.exe" --initial-view chat --agent-backend host:custom:CMD --agent-custom-command "' + $command + '"' }
        ) }); persistedWorkspaces = @{} }
        $app = Start-Terminal -Package Dev -PassFre $true -Settings @{
            acpAgent = 'custom:cmd'; acpCustomCommand = $command; acpCustomCommands = @($command, $picker)
            firstWindowPreference = 'persistedLayout'; defaultProfile = $profile; startupActions = ''
            agentSessionManagementEnabled = $false; autoErrorDetectionEnabled = $false; autoFixEnabled = $false
            'warning.confirmOnClose' = 'never'; profiles = @{ list = @(@{ guid = $profile; name = 'Restore'; commandline = 'cmd.exe /d' }) }
        } -State $state
        try {
            (Get-WtTabs -App $app -WindowId $app.WindowId).title | Should -Contain 'Alias restore'
            Wait-Until -TimeoutSec 25 -Because 'restored alias must open a real conversation' -Condition {
                (Test-Path $log) -and (Select-String -LiteralPath $log -SimpleMatch '|session/new|' -Quiet)
            } | Out-Null
            $pane = Wait-NewAgentPaneSession -App $app
            $pane.AcpSessionId | Should -Match '^interaction-(\d+)-'
            $provider = Get-Process -Id ([int]($pane.AcpSessionId -split '-')[1])
            Close-WtPane -App $app -SessionId $pane.PaneSessionId
            Wait-Until -TimeoutSec 15 -Because 'the last alias session closed' -Condition {
                Select-String -LiteralPath $log -SimpleMatch "|session/close|$($pane.AcpSessionId)" -Quiet
            } | Out-Null
            New-WtTab -App $app -Command 'cmd.exe /d' -Title 'Warm alias' | Out-Null
            Open-AgentPane -App $app | Out-Null
            $next = Wait-NewAgentPaneSession -App $app -ExcludePaneSessionId $pane.PaneSessionId
            $next.AcpSessionId | Should -Match "^interaction-$($provider.Id)-"
            $provider.HasExited | Should -BeFalse

            # Two independent ACP servers can allocate the same session ID.
            $picker = "$picker -FirstSessionId $($next.AcpSessionId)"
            Set-WtSetting -App $app -Key acpCustomCommands -Value @($command, $picker) | Out-Null
            Wait-Until -TimeoutSec 15 -Because 'the namesake picker command is applied' -Condition {
                (Invoke-WtCli -App $app -Arguments @('get-settings','--custom-acp-commands')).'custom:cmd' -ceq $picker
            } | Out-Null
            New-WtTab -App $app -Command 'cmd.exe /d' -Title 'Same ID' | Out-Null
            Open-AgentPane -App $app | Out-Null
            $before = Wait-NewAgentPaneSession -App $app -ExcludePaneSessionId $next.PaneSessionId
            Send-AgentPrompt -App $app -PaneSessionId $before.PaneSessionId -Text '/agent custom:cmd' | Out-Null
            $picked = Wait-NewAgentPaneSession -App $app -ExcludePaneSessionId @($next.PaneSessionId, $before.PaneSessionId)
            $picked.AcpSessionId | Should -BeExactly $next.AcpSessionId
            $pipe = Get-WtaMasterPipe -App $app
            function Get-CollidingPaneOwners {
                $snapshot = Invoke-Wta -App $app -Arguments @('sessions','list','--master',$pipe,'--json','--include-status','--origin','all')
                $snapshot.sessions | Where-Object { $_.session_id -eq $next.AcpSessionId -and $_.pane_session_id }
            }
            $owners = @(Get-CollidingPaneOwners)
            $owners.pane_session_id | Should -Contain $picked.PaneSessionId
            $owners.pane_session_id | Should -Contain $next.PaneSessionId
            Close-WtPane -App $app -SessionId $picked.PaneSessionId
            Wait-Until -TimeoutSec 15 -Because 'the picker received session/close' -Condition {
                Select-String -LiteralPath "$TestDrive\picker.log" -SimpleMatch "|session/close|$($picked.AcpSessionId)" -Quiet
            } | Out-Null
            Wait-Until -TimeoutSec 15 -Because 'closing the picker leaves the default session intact' -Condition {
                $remaining = @(Get-CollidingPaneOwners)
                $remaining.Count -eq 1 -and $remaining[0].pane_session_id -eq $next.PaneSessionId
            } | Out-Null
        } finally {
            Stop-Terminal -App $app
        }
    }
}

Describe 'Feature: custom ACP picker' -Tag 'Feature', 'CustomAgentPicker' {
    BeforeAll {
        Import-Module (Join-Path $PSScriptRoot '..\ItE2E\ItE2E.psd1') -Force
        if ((Get-ItTestPackage) -ne 'Dev') { throw 'Custom agent picker requires Dev.' }
        $script:fixture = (Resolve-Path (Join-Path $PSScriptRoot '..\fixtures\Mock-AcpInteractionAgent.ps1')).Path
        function New-FixtureCommand([string]$Log, [string]$InitializeGate, [string]$CloseGate) {
            $call = "& '$($script:fixture.Replace("'","''"))' -LogPath '$($Log.Replace("'","''"))'"
            if ($InitializeGate) { $call += " -InitializeGate '$($InitializeGate.Replace("'","''"))'" }
            if ($CloseGate) { $call += " -CloseGate '$($CloseGate.Replace("'","''"))'" }
            $encoded = [Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes($call))
            "pwsh.exe -NoProfile -NonInteractive -EncodedCommand $encoded"
        }
        $script:logs = @{}
        $script:previousFixtureDir = $env:IT_PICKER_FIXTURES
        $script:previousShim = $env:IT_ACP_SHIM
        $env:IT_PICKER_FIXTURES = $TestDrive
        $env:IT_ACP_SHIM = Join-Path $TestDrive 'variablefixture.cmd'
        $script:gate = Join-Path $TestDrive 'pause-close'
        $script:logs.pwsh = Join-Path $TestDrive 'pwsh fixture.log'
        $script:logs.cmd = Join-Path $TestDrive 'cmd fixture.log'
        $script:catalog = @(
            '"{0}" -NoProfile -NonInteractive -File "{1}" -LogPath "{2}" -CloseGate "{3}"' -f (Get-Command pwsh.exe).Source, $script:fixture, $script:logs.pwsh, $script:gate
            "cmd.exe /d /c $(New-FixtureCommand $script:logs.cmd)"
        )
        $profile = [guid]::NewGuid().ToString('B')
        $script:app = Start-Terminal -Package Dev -PassFre $true -Settings @{
            acpAgent = 'custom:PWSH'; acpCustomCommand = $script:catalog[0]; acpCustomCommands = $script:catalog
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
        function Open-FixtureTab([string]$Title) {
            $prior = @(Get-AgentPaneSessions -App $script:app | ForEach-Object PaneSessionId)
            New-WtTab -App $script:app -Command 'cmd.exe /d' -Title $Title | Out-Null
            Open-AgentPane -App $script:app | Out-Null
            $pane = Wait-NewAgentPaneSession -App $script:app -ExcludePaneSessionId $prior
            Assert-FixtureSession pwsh $pane
            $pane
        }
        function Select-PickerAgent([string]$PaneId, [string]$Name, [switch]$ExpectPreselected) {
            $target = '^\s*│[> ●]*' + [regex]::Escape("custom:$Name") + '\s'
            Wait-Until -TimeoutSec 15 -IntervalSec 0.2 -Because "custom:$Name to be highlighted in the picker" -Condition {
                $lines = (Get-WtCapture -App $script:app -SessionId $PaneId) -split "`n"
                $selected = $lines -match '^\s*│>' | Select-Object -First 1
                if (!$selected) { return $false }
                if ($ExpectPreselected -or $selected -match $target) { return $selected }
                $row = $lines -match $target | Select-Object -First 1
                $key = if ($row -and $lines.IndexOf($row) -lt $lines.IndexOf($selected)) { 'Up' } else { 'Down' }
                Send-AgentKey -App $script:app -PaneSessionId $PaneId -Key $key | Out-Null
            } | Should -Match $target
            Send-AgentKey -App $script:app -PaneSessionId $PaneId -Key Enter | Out-Null
        }
        function Wait-FixtureInitialize([string]$Log) {
            Wait-Until -TimeoutSec 20 -Because "fixture initialization in $Log" -Condition {
                (Test-Path $Log) -and (Select-String -LiteralPath $Log -SimpleMatch '|initialize' -Quiet)
            } | Out-Null
            Get-Process -Id ([int]((Get-Content $Log -First 1) -split '\|')[0])
        }
        # Account for the initial pre-warmed pane even when a single case is filtered in.
        Open-AgentPane -App $script:app | Out-Null
        $script:initial = Wait-NewAgentPaneSession -App $script:app
        Assert-FixtureSession pwsh $script:initial
    }
    BeforeEach {
        $current = Get-WtSettingsObject -App $script:app
        if ($current.acpAgent -cne 'custom:PWSH') { Set-WtSetting -App $script:app -Key acpAgent -Value 'custom:PWSH' | Out-Null }
        if ($current.acpCustomCommand -cne $script:catalog[0]) { Set-WtSetting -App $script:app -Key acpCustomCommand -Value $script:catalog[0] | Out-Null }
        if ($current.acpCustomCommands.Count -ne 2 -or $current.acpCustomCommands[0] -cne $script:catalog[0] -or $current.acpCustomCommands[1] -cne $script:catalog[1]) {
            Set-WtSetting -App $script:app -Key acpCustomCommands -Value $script:catalog | Out-Null
        }
        Wait-Until -TimeoutSec 15 -Because 'the host applied the fixture catalog' -Condition {
            $applied = Invoke-WtCli -App $script:app -Arguments @('get-settings', '--custom-acp-commands')
            $applied.'custom:pwsh' -ceq $script:catalog[0] -and $applied.'custom:cmd' -ceq $script:catalog[1]
        } | Out-Null
    }
    AfterAll {
        $env:IT_PICKER_FIXTURES = $script:previousFixtureDir
        $env:IT_ACP_SHIM = $script:previousShim
        if ($script:app) {
            Stop-Terminal -App $script:app -RestoreSettings $false
            Wait-Until -TimeoutSec 20 -Because 'Dev package processes to exit' -Condition {
                -not @(Get-WtProcessesForApp -App $script:app -IncludePackageExecutables).Count
            } | Out-Null
            Assert-WtPackageInactive -App $script:app
            Restore-WtConfig -App $script:app
        }
    }
    It 'Shows absolute path guidance when a batch script is missing from PATH' {
        $pane = Open-FixtureTab 'Missing batch'
        Set-WtSetting -App $script:app -Key acpCustomCommands -Value @('missing-picker-1548.cmd') | Out-Null
        Wait-Until -TimeoutSec 15 -Because 'the missing script must be in the catalog' -Condition {
            (Invoke-WtCli -App $script:app -Arguments @('get-settings', '--custom-acp-commands')).'custom:missing-picker-1548'
        } | Out-Null
        $before = Get-ItLogText -App $script:app -Name 'wta-main_helper-*.log' -SinceStart
        Send-AgentPrompt -App $script:app -PaneSessionId $pane.PaneSessionId -Text '/agent custom:missing-picker-1548' | Out-Null
        $setup = Wait-SetupPane $script:app $before 'absolute\s+path'
        (Get-WtCapture -App $script:app -SessionId $setup) | Should -MatchExactly 'PATH'
    }
    It 'Custom ACP picker switches only the selected tab' {
        $sibling = $script:initial
        $master = Get-WtaMasterPipe -App $script:app -IncludeIdentity
        $listener = Start-WtEventListener -App $script:app -WaitForReady
        try {
            $pane = Open-FixtureTab 'Picker target'
            $offered = Wait-WtEvent -Listener $listener -TimeoutSec 20 -Predicate {
                $_.method -eq 'agent_config_changed' -and $_.params.tab_id -and $_.params.custom_acp_revisions.'custom:cmd' -and
                    (Get-AgentPaneSession -App $script:app -TabId $_.params.tab_id).PaneSessionId -eq $pane.PaneSessionId
            }
        } finally {
            Stop-WtEventListener -Listener $listener
        }
        $owner = $offered.params.tab_id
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
        Select-PickerAgent $pane.PaneSessionId cmd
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
        $original = Open-FixtureTab 'Switch race'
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
        $recovery = Wait-SetupPane $script:app $before 'Select agent'
        Get-AgentPaneSession -App $script:app -PaneSessionId $recovery | Should -BeNullOrEmpty
        (Get-WtCapture -App $script:app -SessionId $recovery) | Should -Match 'custom\s+agent\s+changed'
        if ($Choice -eq 'pwsh') {
            $old = @(Get-WtWindows -App $script:app).window_id
            Send-WtWindowKey -App $script:app -Vk 0x50 -Ctrl -Shift | Out-Null
            Wait-Until -TimeoutSec 10 -Because 'command palette to open' -Condition { Test-CommandPaletteOpen -App $script:app } | Out-Null
            Set-UiValue -App $script:app -Selector '_searchBox' -Value 'Move tab to a new window' | Out-Null
            Wait-UiElement -App $script:app -Selector 'Move tab to a new window' | Out-Null
            & winapp ui invoke 'Move tab to a new window' -w ([string]$script:app.Hwnd) | Out-Null
            if ($LASTEXITCODE) { throw 'Failed to invoke Move tab to a new window' }
            Wait-Until -TimeoutSec 15 -Because 'recovery tab moved' -Condition {
                @(Get-WtWindows -App $script:app).window_id | Where-Object { $_ -notin $old }
            } | Out-Null
        }
        if ($Choice -eq 'cmd') {
            $listener = Start-WtEventListener -App $script:app -WaitForReady
            try {
                Set-WtSetting -App $script:app -Key acpCustomCommands -Value $script:catalog | Out-Null
                Wait-WtEvent -Listener $listener -TimeoutSec 15 -Predicate {
                    $_.method -eq 'agent_config_changed' -and $_.params.custom_acp_revisions.'custom:cmd'
                } | Out-Null
            } finally {
                Stop-WtEventListener -Listener $listener
            }
        }
        Send-AgentKey -App $script:app -PaneSessionId $recovery -Key Enter | Out-Null
        Select-PickerAgent $recovery $Choice -ExpectPreselected:($Choice -eq 'cmd')
        $resumed = Wait-NewAgentPaneSession -App $script:app -ExcludePaneSessionId $priorPanes
        Assert-FixtureSession $Choice $resumed
        $resumed.AcpSessionId | Should -Not -Be $original.AcpSessionId
    }
    It 'Keeps a removed provider alive until its last disconnected helper finishes closing' {
        $log = Join-Path $TestDrive 'disconnect.log'
        $gate = Join-Path $TestDrive 'pause-disconnect'
        $replacementLog = Join-Path $TestDrive 'replacement.log'
        $command, $replacement = foreach ($path in $log, $replacementLog) {
            "cmd.exe /d /c $(New-FixtureCommand $path -CloseGate $gate)"
        }
        Set-WtSetting -App $script:app -Key acpCustomCommands -Value @($command) | Out-Null
        Wait-FixtureInitialize $log | Out-Null
        $pane = Open-FixtureTab 'Disconnect cleanup'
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
        $command = "cmd.exe /d /c $(New-FixtureCommand $log -InitializeGate $gate)"
        $probe = Join-Path $TestDrive 'after-removal.cmd'
        $probeLog = Join-Path $TestDrive 'after-removal.log'
        Set-Content -LiteralPath $probe -Encoding ascii -Value "@$(New-FixtureCommand $probeLog)"
        New-Item -ItemType File -Path $gate | Out-Null
        try {
            Set-WtSetting -App $script:app -Key acpCustomCommands -Value @($command) | Out-Null
            $process = Wait-FixtureInitialize $log
            # Only the post-removal catalog contains this distinct discovery agent.
            Set-WtSetting -App $script:app -Key acpCustomCommands -Value @("`"$probe`"") | Out-Null
            Wait-FixtureInitialize $probeLog | Out-Null
            $process.HasExited | Should -BeFalse -Because 'the old initialize is still gated'
        } finally {
            Remove-Item -LiteralPath $gate
        }
        $process.WaitForExit(15000) | Should -BeTrue
    }
    It 'Rejects a removed picker selection while its agent is initializing' {
        $gate = Join-Path $TestDrive 'pause-selection'
        $log = Join-Path $TestDrive 'selection.log'
        $command = "cmd.exe /d /c $(New-FixtureCommand $log -InitializeGate $gate)"
        $pane = Open-FixtureTab 'Pending selection'
        New-Item -ItemType File -Path $gate | Out-Null
        try {
            Set-WtSetting -App $script:app -Key acpCustomCommands -Value @($command) | Out-Null
            $pendingProcess = Wait-FixtureInitialize $log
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
    It 'Resolves a variable-based custom command for <Id>' -ForEach @(
        @{ Id = 'custom:cmd'; Command = '"%SystemRoot%\System32\cmd.exe" /d /c'; Shim = $null }
        @{ Id = 'custom:agentfixture'; Command = '%IT_PICKER_FIXTURES%\agentfixture'; Shim = 'agentfixture.cmd' }
        @{ Id = 'custom:%it_acp_shim%'; Command = '%IT_ACP_SHIM%'; Shim = 'variablefixture.cmd' }
    ) {
        $script:logs.variable = Join-Path $TestDrive "$($Id.Substring(7)).log"
        $fixtureCommand = New-FixtureCommand $script:logs.variable
        if ($Shim) {
            Set-Content -LiteralPath (Join-Path $TestDrive $Shim) -Encoding ascii -Value "@$fixtureCommand"
        } else {
            $command = "$command $fixtureCommand"
        }
        Set-WtSetting -App $script:app -Key acpCustomCommands -Value @($command) | Out-Null
        Wait-Until -TimeoutSec 15 -Because 'the applied command retains the literal variable' -Condition {
            (Invoke-WtCli -App $script:app -Arguments @('get-settings','--custom-acp-commands')).$Id -ceq $command
        } | Out-Null
        Wait-FixtureInitialize $script:logs.variable | Out-Null
        $pane = Open-FixtureTab 'Variable picker'
        $prior = @(Get-AgentPaneSessions -App $script:app | ForEach-Object PaneSessionId)
        Send-AgentPrompt -App $script:app -PaneSessionId $pane.PaneSessionId -Text "/agent $Id" | Out-Null
        $target = Wait-NewAgentPaneSession -App $script:app -ExcludePaneSessionId $prior
        Assert-FixtureSession variable $target
    }
    It 'Selects a Unicode custom command with a space before the extension' {
        $shim = Join-Path $TestDrive 'Ägent .cmd'
        $script:logs.unicode = Join-Path $TestDrive 'unicode.log'
        Set-Content -LiteralPath $shim -Encoding ascii -Value "@$(New-FixtureCommand $script:logs.unicode)"
        $command = "`"$shim`""
        Set-WtSetting -App $script:app -Key acpCustomCommands -Value @($command) | Out-Null
        Wait-Until -TimeoutSec 15 -Because 'the normalized ID preserves the exact command' -Condition {
            (Invoke-WtCli -App $script:app -Arguments @('get-settings', '--custom-acp-commands')).PSObject.Properties |
                Where-Object { $_.Name -ceq 'custom:ägent' -and $_.Value -ceq $command }
        } | Out-Null
        $pane = Open-FixtureTab 'Unicode picker'
        $prior = @(Get-AgentPaneSessions -App $script:app | ForEach-Object PaneSessionId)
        Send-AgentPrompt -App $script:app -PaneSessionId $pane.PaneSessionId -Text '/agent custom:Ägent' | Out-Null
        $target = Wait-NewAgentPaneSession -App $script:app -ExcludePaneSessionId $prior
        Assert-FixtureSession unicode $target
    }
    It 'Editing the command behind a default alias preserves the alias and its namesake' {
        $other = 'picker-local-1472 --other'
        $original = 'picker-original-1472 --first'
        Set-WtSettings -App $script:app -Settings @{
            acpAgent = 'custom:picker-local-1472'; acpCustomCommand = $original; acpCustomCommands = @($other, $original)
        } | Out-Null
        Open-WtSettings -App $script:app -TimeoutSec 20 | Out-Null
        Open-AgentSettings
        Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes
        $root = [Windows.Automation.AutomationElement]::FromHandle([IntPtr][long]$script:app.Hwnd)
        $edit = [Windows.Automation.PropertyCondition]::new(
            [Windows.Automation.AutomationElement]::AutomationIdProperty, 'CustomAgentEditButton')
        foreach ($command in 'picker-original-1472 --second', 'picker-renamed-1472 --third') {
            Invoke-UiElement -App $script:app -Selector AcpAgentComboBox | Out-Null
            $button = Wait-Until -TimeoutSec 10 -Because 'the backing command follows the unrelated command' -Condition {
                $buttons = $root.FindAll([Windows.Automation.TreeScope]::Descendants, $edit)
                if ($buttons.Count -eq 2) { return $buttons[1] }
            }
            $button.GetCurrentPattern([Windows.Automation.InvokePattern]::Pattern).Invoke()
            Set-UiValue -App $script:app -Selector CustomAcpCommandBox -Value $command | Out-Null
            Invoke-UiElement -App $script:app -Selector CustomAcpAgentSaveButton | Out-Null
            Invoke-UiElement -App $script:app -Selector SaveButton | Out-Null
            Wait-Until -TimeoutSec 10 -Because 'the backing command was updated' -Condition {
                (Get-WtSettingsObject -App $script:app).acpCustomCommand -ceq $command
            } | Out-Null
            Assert-Setting -App $script:app -Key acpAgent -Value 'custom:picker-local-1472'
            (Get-WtSettingsObject -App $script:app).acpCustomCommands | Should -BeExactly @($other, $command)
        }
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
        Wait-Until -TimeoutSec 10 -Because 'the unrelated preference was saved without rebinding the alias' -Condition {
            (Get-WtSettingsObject -App $script:app).showTokenUsageAndCost -eq $false
        } | Out-Null
        Assert-Setting -App $script:app -Key 'acpAgent' -Value 'custom:pwsh'
        Assert-Setting -App $script:app -Key 'acpCustomCommand' -Value $commands[0]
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
