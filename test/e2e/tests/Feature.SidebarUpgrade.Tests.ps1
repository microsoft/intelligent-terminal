#Requires -Modules @{ ModuleName='Pester'; ModuleVersion='5.0.0' }
# No real provider prompts. Preflight closes the exact-source Dev package before fixture setup.
Describe 'Feature: Sidebar upgrade' -Tag @('Feature', 'SidebarUpgrade') {
    BeforeAll {
        Import-Module (Join-Path $PSScriptRoot '..\ItE2E\ItE2E.psd1') -Force
        Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes
        . (Join-Path $PSScriptRoot 'helpers\SidebarPersistenceFault.ps1')
        if ($env:ITE2E_PACKAGE -ne 'Dev') { throw 'Sidebar upgrade requires explicit Dev.' }
        $script:target = Resolve-ItApp -Package Dev
        Stop-StaleItInstances -App $script:target
        if (-not $env:ITE2E_EXPECTED_APP_SHA256 -or -not $env:ITE2E_EXPECTED_WTA_SHA256) {
            throw 'Exact-source app and WTA hashes are required.'
        }
        (Get-FileHash (Join-Path $script:target.InstallLocation 'TerminalApp.dll')).Hash |
            Should -Be $env:ITE2E_EXPECTED_APP_SHA256
        (Get-FileHash $script:target.WtaPath).Hash | Should -Be $env:ITE2E_EXPECTED_WTA_SHA256
        function Assert-UpgradeInactive {
            @(Get-WtProcessesForApp -App $script:target -IncludePackageExecutables) | Should -HaveCount 0
        }
        function Get-UpgradeVisiblePeer {
            param([string]$Id)
            $root = [Windows.Automation.AutomationElement]::FromHandle([IntPtr][long]$script:app.Hwnd)
            $root.Current.ProcessId | Should -Be $script:app.Pid
            $condition = [Windows.Automation.PropertyCondition]::new(
                [Windows.Automation.AutomationElement]::AutomationIdProperty, $Id)
            @($root.FindAll([Windows.Automation.TreeScope]::Descendants, $condition) | Where-Object {
                $_.Current.ProcessId -eq $script:app.Pid -and -not $_.Current.IsOffscreen -and
                    $_.Current.BoundingRectangle.Width -gt 0 -and $_.Current.BoundingRectangle.Height -gt 0
            })
        }
        function Start-UpgradeFixture {
            param(
                [bool]$Migration,
                [string]$Layout = 'horizontal',
                [ValidateSet('Sidebar', 'Horizontal')][string]$Cohort = 'Sidebar',
                [bool]$TabsInTitlebar = $true
            )
            Assert-UpgradeInactive
            Backup-WtConfig -App $script:target
            $script:ownsConfig = $true
            Clear-WtConfig -App $script:target
            Set-WtState -App $script:target -Key sidebarLayoutMigrationCompleted -Value $Migration | Out-Null
            $rolloutId = if ($Cohort -eq 'Sidebar') { '{00000000-0000-0000-0000-000000000001}' } else { '{00000000-0000-0000-0000-000000000002}' }
            Set-WtState -App $script:target -Key featureRolloutId -Value $rolloutId | Out-Null
            Set-WtState -App $script:target -Key sidebarRolloutVersion -Value $(if ($Migration) { 1 } else { 0 }) | Out-Null
            Set-WtState -App $script:target -Key sidebarRolloutAssignment -Value $(if ($Migration) { $Cohort } else { '' }) | Out-Null
            Set-WtSettings -App $script:target -Settings @{
                language = 'en-US'; tabLayout = $Layout; startupActions = ''
                firstWindowPreference = 'defaultProfile'; windowingBehavior = 'useNew'
                showTabsInTitlebar = $TabsInTitlebar; alwaysShowTabs = $true
                autoErrorDetectionEnabled = $false; 'warning.confirmOnClose' = 'never'
                acpAgent = 'custom:sidebar-upgrade'; acpCustomCommand = 'cmd.exe /c exit'
            } | Out-Null
            $script:app = Start-Terminal -Package Dev -Backup $false -CleanSettings $false
        }
        function Restart-UpgradeFixture {
            Stop-Terminal -App $script:app -RestoreSettings $false
            Assert-UpgradeInactive
            $script:app = Start-Terminal -Package Dev -Backup $false -CleanSettings $false
        }
    }
    BeforeEach {
        $script:app = $null
        $script:ownsConfig = $false
        Assert-UpgradeInactive
        foreach ($path in @($script:target.SettingsPath, $script:target.StatePath)) {
            if ((Test-Path "$path.e2ebak") -or (Test-Path "$path.e2ebak.missing")) {
                throw "Recover existing backup before upgrade fixtures: $path"
            }
        }
    }
    AfterEach {
        if ($script:app) {
            Stop-Terminal -App $script:app -RestoreSettings $false
        }
        if ($script:app -or $script:ownsConfig) {
            Assert-UpgradeInactive
            Restore-WtConfig -App $script:target
        }
    }
    It 'Sidebar upgrade migrates Horizontal only once' {
        Start-UpgradeFixture -Migration $false
        Wait-Until -TimeoutSec 10 -Because 'upgrade persists its completed migration and Sidebar preference' -Condition {
            (Get-WtStateObject -App $script:app).sidebarLayoutMigrationCompleted -eq $true -and
                (Get-WtSetting -App $script:app -Key tabLayout) -eq 'vertical'
        } | Out-Null
        @(Get-UpgradeVisiblePeer ItemsList) | Should -HaveCount 1
        Set-WtSetting -App $script:app -Key tabLayout -Value horizontal | Out-Null
        Restart-UpgradeFixture
        (Get-WtSetting -App $script:app -Key tabLayout) | Should -Be horizontal
        (Get-WtStateObject -App $script:app).sidebarLayoutMigrationCompleted | Should -BeTrue
        @(Get-UpgradeVisiblePeer VerticalTabsHeader) | Should -HaveCount 0
    }
    It 'Horizontal rollout preserves the selected layout (<Scenario>)' -ForEach @(
        @{ Scenario = 'new rollout with titlebar tabs'; Migration = $false; TabsInTitlebar = $true }
        @{ Scenario = 'completed rollout with separate tab row'; Migration = $true; TabsInTitlebar = $false }
    ) {
        Start-UpgradeFixture -Migration $Migration -Cohort Horizontal -TabsInTitlebar $TabsInTitlebar
        (Get-WtSetting -App $script:app -Key tabLayout) | Should -Be horizontal
        (Get-WtStateObject -App $script:app).sidebarRolloutAssignment | Should -Be Horizontal
        Restart-UpgradeFixture
        Set-WtSetting -App $script:app -Key tabLayout -Value vertical | Out-Null
        Wait-Until -TimeoutSec 10 -Condition { @(Get-UpgradeVisiblePeer VerticalTabsHeader).Count -eq 1 } | Out-Null
    }
    It 'Sidebar migration persistence failure warns and retries without false completion' {
        Backup-WtConfig -App $script:target
        $script:ownsConfig = $true
        $script:target | Add-Member ConfigBackupOwned $true -Force
        Clear-WtConfig -App $script:target
        Set-WtState -App $script:target -Key sidebarLayoutMigrationCompleted -Value $false | Out-Null
        Set-WtState -App $script:target -Key featureRolloutId -Value '{00000000-0000-0000-0000-000000000001}' | Out-Null
        Set-WtState -App $script:target -Key sidebarRolloutVersion -Value 0 | Out-Null
        Set-WtState -App $script:target -Key sidebarRolloutAssignment -Value '' | Out-Null
        Set-WtSettings -App $script:target -Settings @{
            language = 'en-US'; tabLayout = 'horizontal'; startupActions = ''
            firstWindowPreference = 'defaultProfile'; windowingBehavior = 'useNew'
            autoErrorDetectionEnabled = $false; 'warning.confirmOnClose' = 'never'
            acpAgent = 'custom:sidebar-upgrade'; acpCustomCommand = 'cmd.exe /c exit'
        } | Out-Null
        $lock = Open-TestSidebarPersistenceLock -App $script:target -Path $script:target.StatePath
        try {
            $script:app = Start-Terminal -Package Dev -Backup $false -CleanSettings $false
            $messages = @(Get-WtReswTextValues -Key FailedToWriteToSettings)
            $messages.Count | Should -BeGreaterThan 0
            $warning = {
                $root = [Windows.Automation.AutomationElement]::FromHandle([IntPtr][long]$script:app.Hwnd)
                $root.Current.ProcessId | Should -Be $script:app.Pid
                @($root.FindAll([Windows.Automation.TreeScope]::Descendants,
                    [Windows.Automation.Condition]::TrueCondition) | Where-Object {
                    $name = $_.Current.Name
                    $_.Current.ProcessId -eq $script:app.Pid -and -not $_.Current.IsOffscreen -and
                        $_.Current.BoundingRectangle.Width -gt 0 -and $_.Current.BoundingRectangle.Height -gt 0 -and
                        @($messages | Where-Object { $name.Contains($_) }).Count -gt 0
                })
            }
            Wait-Until -TimeoutSec 10 -Because 'a real shared-file write failure produces a visible warning' -Condition {
                @(& $warning).Count -gt 0
            } | Out-Null
            $warningPeers = @(& $warning)
            $dialog = $warningPeers[0]
            while ($dialog -and $dialog.Current.ClassName -notmatch 'ContentDialog') {
                $dialog = [Windows.Automation.TreeWalker]::ControlViewWalker.GetParent($dialog)
            }
            $dialog | Should -Not -BeNullOrEmpty -Because 'only the identified warning dialog may be dismissed'
            $dialog.Current.ProcessId | Should -Be $script:app.Pid
            $okNames = @(Get-WtReswTextValues -Key Ok)
            $buttons = @($dialog.FindAll([Windows.Automation.TreeScope]::Descendants,
                [Windows.Automation.Condition]::TrueCondition) | Where-Object {
                $_.Current.ControlType -eq [Windows.Automation.ControlType]::Button -and
                    $_.Current.Name -in $okNames -and $_.Current.ProcessId -eq $script:app.Pid -and
                    -not $_.Current.IsOffscreen -and $_.Current.IsEnabled
            })
            $buttons | Should -HaveCount 1 -Because 'ambiguous or foreign modal controls must fail, never receive guessed clicks'
            $buttons[0].GetCurrentPattern([Windows.Automation.InvokePattern]::Pattern).Invoke()
            Wait-Until -TimeoutSec 5 -Because 'the confirmed warning closes and exposes the effective Horizontal layout' -Condition {
                @(& $warning).Count -eq 0 -and @(Get-UpgradeVisiblePeer TabView).Count -eq 1
            } | Out-Null
            (Get-WtStateObject -App $script:app).sidebarLayoutMigrationCompleted | Should -BeFalse
            (Get-WtSetting -App $script:app -Key tabLayout) | Should -Be horizontal
            @(Get-UpgradeVisiblePeer VerticalTabsHeader) | Should -HaveCount 0 -Because 'effective layout must agree with the rolled-back disk preference'
        }
        finally { $lock.Dispose() }
        Restart-UpgradeFixture
        Wait-Until -TimeoutSec 10 -Because 'releasing the real sharing fault permits the first durable migration' -Condition {
            (Get-WtStateObject -App $script:app).sidebarLayoutMigrationCompleted -eq $true -and
                (Get-WtSetting -App $script:app -Key tabLayout) -eq 'vertical'
        } | Out-Null
        @(Get-UpgradeVisiblePeer ItemsList) | Should -HaveCount 1
        Set-WtSetting -App $script:app -Key tabLayout -Value horizontal | Out-Null
        Restart-UpgradeFixture
        (Get-WtSetting -App $script:app -Key tabLayout) | Should -Be horizontal
        (Get-WtStateObject -App $script:app).sidebarLayoutMigrationCompleted | Should -BeTrue
    }

    It 'Absent Sidebar upgrade flags migrate once and open the shell' {
        Backup-WtConfig -App $script:target
        $script:ownsConfig = $true
        Clear-WtConfig -App $script:target
        Set-WtSettings -App $script:target -Settings @{
            language = 'en-US'; startupActions = ''; firstWindowPreference = 'defaultProfile'
            windowingBehavior = 'useNew'; autoErrorDetectionEnabled = $false
            acpAgent = 'custom:sidebar-upgrade'; acpCustomCommand = 'cmd.exe /c exit'
        } | Out-Null
        $settings = Get-WtSettingsObject -App $script:target
        $settings.PSObject.Properties.Remove('tabLayout')
        $settings | ConvertTo-Json -Depth 64 | Set-Content -LiteralPath $script:target.SettingsPath
        $state = Get-WtStateObject -App $script:target
        if (-not $state) { $state = [pscustomobject]@{} }
        foreach ($key in @('sidebarLayoutMigrationCompleted', 'sidebarRolloutVersion', 'sidebarRolloutAssignment')) {
            $state.PSObject.Properties.Remove($key)
        }
        $state | Add-Member featureRolloutId '{00000000-0000-0000-0000-000000000001}' -Force
        $state | ConvertTo-Json -Depth 64 | Set-Content -LiteralPath $script:target.StatePath
        $script:app = Start-Terminal -Package Dev -Backup $false -CleanSettings $false
        (Get-ActivePane -App $script:app).session_id | Should -Not -BeNullOrEmpty
        Wait-Until -TimeoutSec 10 -Condition {
            (Get-WtSetting -App $script:app -Key tabLayout) -eq 'vertical' -and
                (Get-WtStateObject -App $script:app).sidebarLayoutMigrationCompleted -eq $true
        } | Out-Null
        Stop-Terminal -App $script:app -RestoreSettings $false
        Assert-UpgradeInactive
        $script:app = Start-Terminal -Package Dev -Backup $false -CleanSettings $false
        (Get-ActivePane -App $script:app).session_id | Should -Not -BeNullOrEmpty
        (Get-WtSetting -App $script:app -Key tabLayout) | Should -Be vertical
    }
}
