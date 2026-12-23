#Requires -Modules @{ ModuleName='Pester'; ModuleVersion='5.0.0' }
# Count actual ACP calls, not sidebar rows: hiding a cached list must not pass.
BeforeDiscovery {
    Import-Module (Join-Path $PSScriptRoot '..\ItE2E\ItE2E.psd1') -Force
    $script:ready = (Test-WinAppAvailable) -and (Get-Command pwsh -ErrorAction SilentlyContinue)
}

Describe 'Feature: optional sidebar session discovery' -Tag 'Feature', 'SidebarSessionDiscovery' -Skip:(-not $script:ready) {
    BeforeAll {
        Import-Module (Join-Path $PSScriptRoot '..\ItE2E\ItE2E.psd1') -Force
        $package = Get-ItTestPackage
        $target = Resolve-ItApp -Package $package
        Assert-WtPackageInactive -App $target
        $root = if ($env:ITE2E_ARTIFACT_ROOT) { $env:ITE2E_ARTIFACT_ROOT } else { Join-Path $PSScriptRoot '..\artifacts' }
        $run = New-Item -Type Directory -Path (Join-Path $root ('discovery-' + [guid]::NewGuid().ToString('N'))) -Force
        $script:log = Join-Path $run 'acp.log'
        $history = Join-Path $run 'history.json'
        $script:sid = 'discovery-' + [guid]::NewGuid().ToString('N')
        @{ sessions = @(@{ sessionId = $script:sid; cwd = $run.FullName; title = 'Discovery fixture' }) } |
            ConvertTo-Json -Depth 4 | Set-Content -LiteralPath $history -Encoding utf8
        $fixture = (Resolve-Path (Join-Path $PSScriptRoot '..\fixtures\Mock-AcpChatAgent.ps1')).Path
        $invoke = "& '{0}' -LogPath '{1}' -HistoryPath '{2}'" -f $fixture.Replace("'", "''"), $script:log.Replace("'", "''"), $history.Replace("'", "''")
        $command = 'pwsh -NoProfile -EncodedCommand ' + [Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes($invoke))
        $profile = [guid]::NewGuid().ToString('B')
        $script:app = Start-Terminal -Package $package -PassFre $true -State @{
            featureRolloutId = '{00000000-0000-0000-0000-000000000001}'
            sidebarRolloutVersion = 1; sidebarRolloutAssignment = 'Sidebar'
            sidebarIntroductionShown = $true; sidebarLayoutMigrationCompleted = $true
        } -Settings @{
            acpAgent = 'custom:pwsh'; acpCustomCommand = $command; acpCustomCommands = @($command)
            tabLayout = 'vertical'; sidebarShowRecentAgentSessions = $true; showAgentBottomBar = $true
            agentSessionManagementEnabled = $false; defaultProfile = $profile
            profiles = @{ list = @(@{
                guid = $profile; name = 'Discovery shell'; commandline = 'pwsh.exe -NoLogo -NoProfile'
                environment = @{ PATH = "$($target.InstallLocation);$env:PATH"; WTCLI_PATH = $target.WtcliPath; WT_WTCLI_PATH = $target.WtcliPath }
            }) }
        }
        if ($package -like 'IntelligentTerminal.Worktree.*') {
            $shell = Get-ActivePane -App $script:app
            $proof = Join-Path $run 'identity.json'
            $command = '@($env:WT_COM_CLSID,$env:WT_SESSION,(Get-Command wtcli.exe | Select-Object -First 1).Source,(Get-Command wta.exe | Select-Object -First 1).Source) | ConvertTo-Json | Set-Content -LiteralPath ''{0}''' -f $proof.Replace("'", "''")
            Send-WtInput -App $script:app -SessionId $shell.session_id -Text $command
            Send-WtKeys -App $script:app -SessionId $shell.session_id -Keys @('Enter')
            Wait-Until -TimeoutSec 20 -Because 'the test shell to report its identity' -Condition { Test-Path -LiteralPath $proof } | Out-Null
            $identity = Get-Content -LiteralPath $proof -Raw | ConvertFrom-Json
            $identity[0] | Should -Be $target.PrivateProtocolClsid
            $identity[1] | Should -Be $shell.session_id
            $identity[2] | Should -Be $target.WtcliPath
            $identity[3] | Should -Be $target.WtaPath
            (Invoke-Wta -App $script:app -Arguments @('list-panes', '--json')).panes.session_id | Should -Contain $shell.session_id
        }
        function Read-DiscoverySnapshot {
            Invoke-Wta -App $script:app -Arguments @('sessions', 'list', '--json', '--include-status', '--master', $script:pipe)
        }
        function Get-ListingCount {
            @(Select-String -LiteralPath $script:log -Pattern '^\d+\|list\|' -ErrorAction SilentlyContinue).Count
        }
    }

    AfterAll {
        if ($script:app) {
            Stop-Terminal -App $script:app -RestoreSettings $false
            Wait-Until -TimeoutSec 30 -Because 'the owned package to exit before restoring settings' -Condition {
                try { Assert-WtPackageInactive -App $script:app; $true } catch { $false }
            } | Out-Null
            Assert-WtPackageInactive -App $script:app
            Restore-WtConfig -App $script:app
        }
    }

    It 'Does not launch providers for snapshots; hot toggles preserve the same chat and master' {
        Wait-UiElement -App $script:app -Selector SearchTabsButton -TimeoutSec 15 | Out-Null
        Wait-UiElement -App $script:app -Selector AgentToggleButton -TimeoutSec 15 | Out-Null
        (Test-Until -TimeoutSec 6 -IntervalSec 0.5 -Condition { Test-Path -LiteralPath $script:log }) |
            Should -BeFalse -Because 'the sidebar alone must not initialize the configured agent'
        Open-AgentPane -App $script:app | Out-Null
        $chat = Wait-NewAgentPaneSession -App $script:app -TimeoutSec 45
        $script:pipe = Get-WtaMasterPipe -App $script:app
        (Read-DiscoverySnapshot).history_status | Should -Be 'ready'
        $chat.AcpSessionId | Should -Match '^chat-fixture-'
        (Test-Until -TimeoutSec 6 -IntervalSec 0.5 -Condition { (Get-ListingCount) -gt 0 }) |
            Should -BeFalse -Because 'chat must not implicitly start a history worker'

        Set-WtSetting -App $script:app -Key sidebarSessionAutoDiscoveryEnabled -Value $true | Out-Null
        Wait-Until -TimeoutSec 40 -Because 'periodic listing imports the fixture history' -Condition {
            (Get-ListingCount) -ge 2 -and (Read-DiscoverySnapshot).sessions.session_id -contains $script:sid
        } | Out-Null
        Set-WtSetting -App $script:app -Key sidebarSessionAutoDiscoveryEnabled -Value $false | Out-Null
        $listPid = [int]((Select-String -LiteralPath $script:log -Pattern '^(\d+)\|list\|' | Select-Object -Last 1).Matches[0].Groups[1].Value)
        Wait-Until -TimeoutSec 25 -Because 'dedicated history client exits on opt-out' -Condition {
            -not (Get-Process -Id $listPid -ErrorAction SilentlyContinue)
        } | Out-Null
        $count = Get-ListingCount
        (Test-Until -TimeoutSec 7 -IntervalSec 0.5 -Condition { (Get-ListingCount) -ne $count }) | Should -BeFalse
        (Read-DiscoverySnapshot).sessions.session_id | Should -Contain $script:sid
        (Get-WtaMasterPipe -App $script:app) | Should -BeExactly $script:pipe
        (Get-AgentPaneSession -App $script:app -PaneSessionId $chat.PaneSessionId).AcpSessionId | Should -BeExactly $chat.AcpSessionId

        Invoke-Wta -App $script:app -Arguments @('sessions', 'refresh', '--json', '--master', $script:pipe) | Out-Null
        Wait-Until -TimeoutSec 30 -Because 'one requested rescan with discovery still off' -Condition {
            (Get-ListingCount) -gt $count
        } | Out-Null
        (Test-Until -TimeoutSec 7 -IntervalSec 0.5 -Condition { (Get-ListingCount) -gt ($count + 1) }) | Should -BeFalse
    }
}
