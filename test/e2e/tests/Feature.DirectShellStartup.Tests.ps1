#Requires -Modules @{ ModuleName='Pester'; ModuleVersion='5.0.0' }

Describe 'Feature: direct shell startup' -Tag 'Feature', 'DirectShellStartup' {
    BeforeAll {
        Import-Module (Join-Path $PSScriptRoot '..\ItE2E\ItE2E.psd1') -Force
        $script:package = Get-ItTestPackage
        $script:target = Resolve-ItApp -Package $script:package
    }
    BeforeEach { $script:app = $null }
    AfterEach {
        if ($script:app) {
            Stop-Terminal -App $script:app -RestoreSettings $false
            Wait-Until -TimeoutSec 30 -Because 'the test package to exit' -Condition {
                try { Assert-WtPackageInactive -App $script:app; $true } catch { $false }
            } | Out-Null
            Restore-WtConfig -App $script:app
        }
    }

    It 'Resolves the settings directory on launch and honors a new default on reload' {
        Assert-WtPackageInactive -App $script:target
        $first = [guid]::NewGuid().ToString('B')
        $second = [guid]::NewGuid().ToString('B')
        $marker = [guid]::NewGuid().ToString('N')
        $script:app = Start-Terminal -Package $script:package -Settings @{
            defaultProfile = $first; firstWindowPreference = 'defaultProfile'; startupActions = ''
            agentPanePrewarmEnabled = $false; agentSessionManagementEnabled = $false
            sidebarSessionAutoDiscoveryEnabled = $false; 'warning.confirmOnClose' = 'never'
            profiles = @{ list = @(
                @{ name = 'Initial'; guid = $first; startingDirectory = '%WT_SETTINGS_DIR%'; commandline = "cmd.exe /d /q /k if exist settings.json echo INITIAL_$marker" }
                @{ name = 'Reloaded'; guid = $second; commandline = "cmd.exe /d /q /k echo RELOAD_$marker" }
            ) }
        }
        $original = Get-ActivePane -App $script:app
        Wait-Until -TimeoutSec 12 -Because 'the first profile ran in the settings directory' -Condition {
            (Get-WtCapture -App $script:app -SessionId $original.session_id) -match "INITIAL_$marker"
        } | Out-Null

        Set-WtSetting -App $script:app -Key defaultProfile -Value $second | Out-Null
        Wait-Until -TimeoutSec 12 -Because 'the live settings model has reloaded' -Condition {
            (Invoke-WtCli -App $script:app -Arguments @('get-settings')).defaultProfile -eq $second
        } | Out-Null
        $next = New-WtTab -App $script:app
        $next.session_id | Should -Not -Be $original.session_id
        Wait-Until -TimeoutSec 12 -Because 'the next tab uses the reloaded profile' -Condition {
            (Get-WtCapture -App $script:app -SessionId $next.session_id) -match "RELOAD_$marker"
        } | Out-Null
    }

    It 'New windows open directly into a shell (<Layout>)' -ForEach @(
        @{ Layout = 'vertical'; Cohort = 'Sidebar' }, @{ Layout = 'horizontal'; Cohort = 'Horizontal' }
    ) {
        Assert-WtPackageInactive -App $script:target
        $profile = [guid]::NewGuid().ToString('B')
        $marker = 'SHELL_READY_' + [guid]::NewGuid().ToString('N')
        # Pin only the layout rollout. No setup-completion state or UI input
        # should be necessary for the actual launch command to run.
        $script:app = Start-Terminal -Package $script:package -State @{
            featureRolloutId = if ($Layout -eq 'vertical') { '{00000000-0000-0000-0000-000000000001}' } else { '{00000000-0000-0000-0000-000000000002}' }
            sidebarRolloutVersion = 1; sidebarRolloutAssignment = $Cohort; sidebarLayoutMigrationCompleted = $true
        } -Settings @{
            defaultProfile = $profile; firstWindowPreference = 'defaultProfile'; startupActions = ''; tabLayout = $Layout
            agentPanePrewarmEnabled = $false; agentSessionManagementEnabled = $false; sidebarSessionAutoDiscoveryEnabled = $false
            sidebarShowRecentAgentSessions = $false; 'warning.confirmOnClose' = 'never'
            profiles = @{ list = @(@{ name = 'Direct shell'; guid = $profile; commandline = "cmd.exe /d /q /k echo $marker" }) }
        }
        $pane = Get-ActivePane -App $script:app
        $pane.session_id | Should -Not -BeNullOrEmpty
        $pane.is_agent_pane | Should -Not -BeTrue
        Wait-Until -TimeoutSec 12 -Because 'the startup command ran without a click' -Condition {
            (Get-WtCapture -App $script:app -SessionId $pane.session_id) -match $marker
        } | Out-Null
        @(Get-WtTabs -App $script:app -WindowId $script:app.WindowId) | Should -HaveCount 1
        Get-WtSetting -App $script:app -Key tabLayout | Should -Be $Layout
        @(Get-CimInstance Win32_Process -Filter "Name='wta.exe' AND ParentProcessId=$($script:app.Pid)" |
            Where-Object { $_.ExecutablePath -eq $script:app.WtaPath -and $_.CommandLine -match '\s--(connect-)?master\s' }) | Should -HaveCount 0
    }
}
