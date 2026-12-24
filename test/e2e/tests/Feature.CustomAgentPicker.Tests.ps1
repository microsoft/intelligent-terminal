#Requires -Modules @{ ModuleName='Pester'; ModuleVersion='5.0.0' }

Describe 'Feature: custom ACP picker' -Tag 'Feature', 'CustomAgentPicker' {
    BeforeAll {
        Import-Module (Join-Path $PSScriptRoot '..\ItE2E\ItE2E.psd1') -Force
        if ((Get-ItTestPackage) -ne 'Dev') { throw 'Custom agent picker requires Dev.' }
        $fixture = (Resolve-Path (Join-Path $PSScriptRoot '..\fixtures\Mock-AcpInteractionAgent.ps1')).Path
        $script:logs = @{}
        $commands = foreach ($name in 'pwsh', 'cmd') {
            $script:logs[$name] = Join-Path $TestDrive "$name fixture.log"
            if ($name -eq 'pwsh') {
                '"{0}" -NoProfile -NonInteractive -File "{1}" -LogPath "{2}"' -f (Get-Command pwsh.exe).Source, $fixture, $script:logs[$name]
                continue
            }
            $call = "& '$($fixture.Replace("'","''"))' -LogPath '$($script:logs[$name].Replace("'","''"))'"
            $encoded = [Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes($call))
            "cmd.exe /d /c pwsh.exe -NoProfile -NonInteractive -EncodedCommand $encoded"
        }
        $profile = [guid]::NewGuid().ToString('B')
        $script:app = Start-Terminal -Package Dev -PassFre $true -Settings @{
            acpAgent = 'custom:PWSH'; acpCustomCommand = $commands[0]; acpCustomCommands = $commands
            showTokenUsageAndCost = $true
            agentSessionManagementEnabled = $false; autoErrorDetectionEnabled = $false; autoFixEnabled = $false
            firstWindowPreference = 'defaultProfile'; defaultProfile = $profile; startupActions = ''
            'warning.confirmOnClose' = 'never'; language = 'en-US'
            profiles = @{ list = @(@{ guid = $profile; name = 'Picker test'; commandline = 'cmd.exe /d' }) }
        } -State @{ persistedWindowLayouts = @(); persistedWorkspaces = @{} }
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
        $master = Get-WtaMasterPipe -App $script:app
        New-WtTab -App $script:app -Command 'cmd.exe /d' -Title 'Picker target' | Out-Null
        Open-AgentPane -App $script:app | Out-Null
        $pane = Wait-NewAgentPaneSession -App $script:app -ExcludePaneSessionId $sibling.PaneSessionId -TimeoutSec 30
        Assert-FixtureSession pwsh $pane
        Invoke-AgentMenuItem -App $script:app -PaneSessionId $pane.PaneSessionId -Name '/agent' | Out-Null
        Assert-AgentPaneText -App $script:app -PaneSessionId $pane.PaneSessionId -Pattern 'custom:cmd' -TimeoutSec 15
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
        (Get-AgentPaneSession -App $script:app -PaneSessionId $target.PaneSessionId).AcpSessionId | Should -Be $target.AcpSessionId
        Close-WtPane -App $script:app -SessionId $target.PaneSessionId
        Wait-Until -TimeoutSec 15 -Because 'the stale agent pane closes' -Condition {
            -not (Get-AgentPaneSession -App $script:app -PaneSessionId $target.PaneSessionId)
        } | Out-Null
        Invoke-UiElement -App $script:app -Selector 'AgentToggleButton' | Out-Null
        Invoke-UiElement -App $script:app -Selector 'Reset this tab' | Out-Null
        $reset = Wait-NewAgentPaneSession -App $script:app -ExcludePaneSessionId $sibling.PaneSessionId
        Assert-FixtureSession pwsh $reset
        $reset.AcpSessionId | Should -Not -Be $back.AcpSessionId
        (Get-AgentPaneSession -App $script:app -PaneSessionId $sibling.PaneSessionId).AcpSessionId | Should -Be $sibling.AcpSessionId
        Assert-Setting -App $script:app -Key 'acpAgent' -Value 'custom:PWSH'
        (Get-WtaMasterPipe -App $script:app) | Should -Be $master
    }
    It 'Saving an unrelated preference preserves case-conflicting custom commands' {
        $commands = @('picker-fixture-1472 --first', 'PICKER-FIXTURE-1472 --last')
        Set-WtSetting -App $script:app -Key acpCustomCommands -Value $commands | Out-Null
        Open-WtSettings -App $script:app -TimeoutSec 20 | Out-Null
        Invoke-SettingsNav -App $script:app -NavItem AIAgentsNavItem
        Invoke-UiElement -App $script:app -Selector ShowTokenUsageAndCostToggle | Out-Null
        Invoke-UiElement -App $script:app -Selector SaveButton | Out-Null
        Wait-Until -TimeoutSec 10 -Because 'the unrelated preference was saved' -Condition {
            (Get-WtSettingsObject -App $script:app).showTokenUsageAndCost -eq $false
        } | Out-Null
        $saved = (Get-WtSettingsObject -App $script:app).acpCustomCommands
        foreach ($command in $commands) { ($saved -ccontains $command) | Should -BeTrue -Because $command }
    }
}
