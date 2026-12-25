#Requires -Modules @{ ModuleName='Pester'; ModuleVersion='5.0.0' }
# Copyright (c) Microsoft Corporation.
# Licensed under the MIT license.
# Only this fixture's PowerShell processes, explicit COM addresses and HWND-scoped UIA.
BeforeDiscovery {
    $script:Ready = $env:ITE2E_PACKAGE -like 'IntelligentTerminal.Worktree.*'
}

Describe 'Feature: live hidden panes' -Tag @('Feature', 'PaneVisibility') -Skip:(-not $script:Ready) {
    BeforeAll {
        Import-Module (Join-Path $PSScriptRoot '..\ItE2E\ItE2E.psd1') -Force
        Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes
        $script:app = $null
        $script:originalEnv = @{}
        foreach ($key in 'PATH','WT_WTCLI_PATH','WTCLI_PATH','WT_COM_CLSID') {
            $script:originalEnv[$key] = [Environment]::GetEnvironmentVariable($key)
        }
        $pkg = Get-ItTestPackage
        if ($pkg -notlike 'IntelligentTerminal.Worktree.*') { throw 'An isolated private Dev package is required.' }
        $target = Resolve-ItApp -Package $pkg
        Assert-WtPackageInactive -App $target
        foreach ($binary in @{
            'TerminalApp.dll' = $env:ITE2E_EXPECTED_APP_SHA256
            'Microsoft.Terminal.Control.dll' = $env:ITE2E_EXPECTED_CONTROL_SHA256
        }.GetEnumerator()) {
            if (!$binary.Value) { throw "Missing exact build hash: $($binary.Key)" }
            (Get-FileHash -LiteralPath (Join-Path $target.InstallLocation $binary.Key)).Hash | Should -Be $binary.Value
        }
        $env:PATH = "$($target.InstallLocation);$env:PATH"
        $env:WT_WTCLI_PATH = $env:WTCLI_PATH = $target.WtcliPath
        $env:WT_COM_CLSID = $target.PrivateProtocolClsid
        (Get-Command wtcli.exe).Source | Should -Be $target.WtcliPath
        (Get-Command wta.exe).Source | Should -Be $target.WtaPath
        $script:shell = '"' + (Get-Command pwsh.exe).Source + '" -NoLogo -NoProfile -NoExit'
        $profile = [guid]::NewGuid().ToString('B')
        $script:app = Start-Terminal -Package $pkg -State @{
            featureRolloutId = '{00000000-0000-0000-0000-000000000001}'; sidebarRolloutVersion = 1
            sidebarRolloutAssignment = 'Sidebar'; sidebarLayoutMigrationCompleted = $true
        } -Settings @{
            language = 'en-US'; tabLayout = 'vertical'; sidebarCollapsed = $false; alwaysShowTabs = $true
            firstWindowPreference = 'defaultProfile'; windowingBehavior = 'useNew'; startupActions = ''
            'warning.confirmOnClose' = 'never'; agentPanePrewarmEnabled = $false; autoErrorDetectionEnabled = $false
            defaultProfile = $profile
            profiles = @{
                defaults = @{ environment = @{ PATH = $env:PATH; WT_WTCLI_PATH = $target.WtcliPath; WTCLI_PATH = $target.WtcliPath } }
                list = @(@{ guid = $profile; name = 'Pane visibility fixture'; commandline = $script:shell; shellIntegrationEnabled = $false })
            }
        }
        $script:app.Launched | Should -BeTrue
        $script:app.ComClsid | Should -Be $target.PrivateProtocolClsid
        function Get-FixtureElement([string]$Id) {
            $root = [Windows.Automation.AutomationElement]::FromHandle([IntPtr][long]$script:app.Hwnd)
            if ($root.Current.ProcessId -ne $script:app.Pid) { throw 'Unexpected window owner.' }
            $condition = [Windows.Automation.PropertyCondition]::new([Windows.Automation.AutomationElement]::AutomationIdProperty, $Id)
            $root.FindAll([Windows.Automation.TreeScope]::Descendants, $condition) | Where-Object {
                $_.Current.ProcessId -eq $script:app.Pid -and !$_.Current.IsOffscreen
            }
        }
        function Write-FixtureText([string]$Session, [string]$Text) {
            $encoded = [Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes($Text))
            Send-WtInput -App $script:app -SessionId $Session -Text "[Console]::Write([Text.Encoding]::UTF8.GetString([Convert]::FromBase64String('$encoded')))"
            Send-WtKeys -App $script:app -SessionId $Session -Keys @('Enter')
        }
    }
    AfterAll {
        try { if ($script:app) { Stop-Terminal -App $script:app } }
        finally {
            foreach ($key in $script:originalEnv.Keys) { [Environment]::SetEnvironmentVariable($key, $script:originalEnv[$key]) }
        }
    }

    It 'retains two hidden connections, output and OSC activity, then restores exactly the requested pane' {
        $a = (Get-ActivePane -App $script:app).session_id
        $script:initialSession = $a
        $check = @'
$dir = Split-Path $env:WTCLI_PATH
if ($env:WT_COM_CLSID -eq '{0}' -and (Get-Command wtcli.exe).Source -eq $env:WTCLI_PATH -and (Get-Command wta.exe).Source -eq (Join-Path $dir 'wta.exe')) {{ wtcli.exe --help | Out-Null; if ($LASTEXITCODE -eq 0) {{ wta.exe --help | Out-Null; if ($LASTEXITCODE -eq 0) {{ 'pane-' + 'routing-ok' }} }} }}
'@ -f $script:app.PrivateProtocolClsid
        Send-WtInput -App $script:app -SessionId $a -Text $check.Trim()
        Send-WtKeys -App $script:app -SessionId $a -Keys @('Enter')
        Wait-Until -TimeoutSec 15 -Because 'the private CLSID and both co-located CLIs work in the shell' -Condition {
            (Get-WtCapture -App $script:app -SessionId $script:initialSession -MaxLines 12).Contains('pane-routing-ok')
        } | Should -BeTrue
        $b = (Split-WtPane -App $script:app -SessionId $a -Direction right -Size 0.5 -Command $script:shell).session_id
        $c = (Split-WtPane -App $script:app -SessionId $b -Direction down -Size 0.5 -Command $script:shell).session_id
        @(@($a, $b, $c) | Sort-Object -Unique).Count | Should -Be 3
        $lastPid = (Get-WtPaneStatus -App $script:app -SessionId $c).pid
        $before = (Get-WtPaneStatus -App $script:app -SessionId $b).pid
        $before | Should -BeGreaterThan 0
        $tag = [guid]::NewGuid().ToString('N').Substring(0,6)
        $labels = @("PaneB-$tag", "PaneC-$tag")
        Write-FixtureText $b "`e]2;$($labels[0])`a`e]7501;state=working`e\"
        Write-FixtureText $c "`e]2;$($labels[1])`a`e]9;4;3;0`a"
        Set-WtPaneFocus -App $script:app -SessionId $a
        Wait-Until -TimeoutSec 15 -Because 'all three sidebar rows and headers are realized before hiding' -Condition {
            @(Get-FixtureElement PaneActivateButton).Count -eq 3 -and @(Get-FixtureElement PaneHeaderHide).Count -eq 3
        } | Should -BeTrue
        foreach ($label in $labels) {
            $script:targetLabel = $label
            $button = Wait-Until -TimeoutSec 15 -Because "header hide for $label" -Condition {
                $buttons = @(Get-FixtureElement PaneHeaderHide | Where-Object { $_.Current.Name.Contains($script:targetLabel) -and $_.Current.IsEnabled })
                if ($buttons.Count -eq 1) { $buttons[0] }
            }
            $button.GetCurrentPattern([Windows.Automation.InvokePattern]::Pattern).Invoke()
        }
        $projected = Wait-Until -TimeoutSec 15 -Quiet -Because 'the canvas shrinks, not the sidebar or its live rows' -Condition {
            $rows = @(Get-FixtureElement PaneActivateButton)
            $rows.Count -eq 3 -and @($rows | Where-Object { $_.Current.Name.Contains('Hidden') }).Count -eq 2 -and
                @(Get-FixtureElement PaneHeaderHide).Count -eq 1
        }
        if (!$projected) {
            $headers = @(Get-FixtureElement PaneHeaderHide | ForEach-Object { $_.Current.Name })
            $rows = @(Get-FixtureElement PaneActivateButton | ForEach-Object { $_.Current.Name })
            throw "Expected one visible header and three sidebar rows (two hidden). Headers: [$($headers -join ' | ')]; rows: [$($rows -join ' | ')]"
        }
        (Get-ActivePane -App $script:app).session_id | Should -Be $a
        $script:marker = 'hidden-output-' + [guid]::NewGuid().ToString('N').Substring(0,6)
        Write-FixtureText $b "$($script:marker)`r`n`e]7501;id=child:state=blocked:kind=question`e\"
        $script:targetLabel = $labels[0]
        Wait-Until -TimeoutSec 15 -Because 'the hidden working pane now has a blocked descendant' -Condition {
            @(Get-FixtureElement PaneActivateButton | Where-Object {
                $_.Current.Name.Contains($script:targetLabel) -and $_.Current.Name.Contains('Hidden') -and $_.Current.Name.Contains('Waiting for input')
            }).Count -eq 1
        } | Should -BeTrue
        (Get-ActivePane -App $script:app).session_id | Should -Be $a
        # Select a different tab first: the inactive row must address its
        # own tab, not the currently focused shell. Only UIA may restore B.
        $other = (New-WtTab -App $script:app -Command $script:shell -Title "Peer-$tag").session_id
        $other | Should -Not -BeNullOrEmpty
        (Get-ActivePane -App $script:app).session_id | Should -Be $other
        $restore = Wait-Until -TimeoutSec 12 -Because 'the hidden badge belongs to the inactive tab' -Condition {
            $buttons = @(Get-FixtureElement PaneActivateButton | Where-Object {
                $_.Current.Name.Contains($script:targetLabel) -and $_.Current.Name.Contains('Hidden') -and $_.Current.IsEnabled
            })
            if ($buttons.Count -eq 1) { $buttons[0] }
        }
        $restore.GetCurrentPattern([Windows.Automation.InvokePattern]::Pattern).Invoke()
        Wait-Until -TimeoutSec 12 -Because 'activating the hidden row restores and focuses B' -Condition {
            (Get-ActivePane -App $script:app).session_id -eq $b
        } | Should -BeTrue
        (Get-WtCapture -App $script:app -SessionId $b -MaxLines 40) | Should -Match $script:marker
        (Get-WtPaneStatus -App $script:app -SessionId $b).pid | Should -Be $before
        $script:targetLabel = $labels[1]
        Wait-Until -TimeoutSec 12 -Because 'only the untouched sibling is still hidden' -Condition {
            $hidden = @(Get-FixtureElement PaneActivateButton | Where-Object { $_.Current.Name.Contains('Hidden') })
            $hidden.Count -eq 1 -and $hidden[0].Current.Name.Contains($script:targetLabel) -and @(Get-FixtureElement PaneHeaderHide).Count -eq 2
        } | Should -BeTrue

        # Remove B without revealing C. Closing the final visible shell A must
        # reveal C rather than close the tab or leave it with a blank canvas.
        $script:targetLabel = $labels[0]
        $close = @(Get-FixtureElement PaneHeaderClose | Where-Object { $_.Current.Name.Contains($script:targetLabel) })
        $close.Count | Should -Be 1
        $close[0].GetCurrentPattern([Windows.Automation.InvokePattern]::Pattern).Invoke()
        Wait-Until -TimeoutSec 12 -Because 'A remains visible and C is still hidden' -Condition {
            @(Get-FixtureElement PaneHeaderClose).Count -eq 1 -and @(Get-FixtureElement PaneActivateButton).Count -eq 2 -and
                (Get-ActivePane -App $script:app).session_id -eq $a
        } | Should -BeTrue
        $close = @(Get-FixtureElement PaneHeaderClose)
        $close.Count | Should -Be 1
        $close[0].GetCurrentPattern([Windows.Automation.InvokePattern]::Pattern).Invoke()
        Wait-Until -TimeoutSec 12 -Because 'C survives in the same tab as its only visible leaf' -Condition {
            (Get-ActivePane -App $script:app).session_id -eq $c -and @(Get-FixtureElement PaneHeaderHide).Count -eq 0
        } | Should -BeTrue
        (Get-WtPaneStatus -App $script:app -SessionId $c).pid | Should -Be $lastPid

        # Removing the selected peer must leave the original live tab usable.
        Set-WtPaneFocus -App $script:app -SessionId $other
        Close-WtPane -App $script:app -SessionId $other
        Wait-Until -TimeoutSec 12 -Because 'the surviving tab regains native selection' -Condition {
            @(Get-WtTabs -App $script:app).Count -eq 1 -and (Get-ActivePane -App $script:app).session_id -eq $c
        } | Should -BeTrue
        (Get-WtPaneStatus -App $script:app -SessionId $c).pid | Should -Be $lastPid
    }
}
