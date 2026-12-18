#Requires -Modules @{ ModuleName='Pester'; ModuleVersion='5.0.0' }

# The private worktree package is intentionally ineligible for real servicing.
# Test the user-facing persistence boundary, never the download/install path.
BeforeDiscovery {
    $script:PrivateAutomaticUpdatePackage = $env:ITE2E_PACKAGE -cmatch '^IntelligentTerminal\.Worktree\.[A-Za-z][A-Za-z0-9]{0,20}_rd9vj3e6a2mbr$'
}

Describe 'Existing-user automatic updates default off and persist' -Tag 'Feature', 'AutomaticUpdateSettings' -Skip:(-not $script:PrivateAutomaticUpdatePackage) {
    BeforeAll {
        $script:app = $null
        $script:configBackedUp = $false
        Import-Module (Join-Path $PSScriptRoot '..\ItE2E\ItE2E.psd1') -Force
        $artifact = $env:ITE2E_ARTIFACT_ROOT
        if (-not $artifact -or -not $env:ITE2E_EXPECTED_APP_SHA256 -or -not $env:ITE2E_EXPECTED_SETTINGS_EDITOR_SHA256) {
            throw 'Pin the candidate artifact root and host/editor hashes before running this test.'
        }
        $package = $env:ITE2E_PACKAGE
        if ($package -cnotmatch '^IntelligentTerminal\.Worktree\.[A-Za-z][A-Za-z0-9]{0,20}_rd9vj3e6a2mbr$') {
            throw 'An explicit private worktree package is required.'
        }
        $script:candidate = Resolve-ItApp -Package $package
        $candidate = $script:candidate
        Stop-StaleItInstances -App $candidate
        $editor = Join-Path $candidate.InstallLocation 'Microsoft.Terminal.Settings.Editor.dll'
        if ((Get-FileHash -LiteralPath $candidate.WindowsTerminal -Algorithm SHA256 -ErrorAction Stop).Hash -ne $env:ITE2E_EXPECTED_APP_SHA256 -or
            (Get-FileHash -LiteralPath $editor -Algorithm SHA256 -ErrorAction Stop).Hash -ne $env:ITE2E_EXPECTED_SETTINGS_EDITOR_SHA256) {
            throw 'The private package does not match the pinned host/editor hashes.'
        }

        $script:originalConfig = @{}
        foreach ($path in @($candidate.SettingsPath, $candidate.StatePath)) {
            if ((Test-Path -LiteralPath "$path.e2ebak") -or (Test-Path -LiteralPath "$path.e2ebak.missing")) {
                throw "A prior test backup requires recovery before this run: $path.e2ebak"
            }
            $script:originalConfig[$path] = if (Test-Path -LiteralPath $path) {
                (Get-FileHash -LiteralPath $path -Algorithm SHA256 -ErrorAction Stop).Hash
            }
            else { $null }
        }
        Assert-WtPackageInactive -App $candidate
        Backup-WtConfig -App $candidate
        $script:configBackedUp = $true
        Clear-WtConfig -App $candidate
        Set-WtSettings -App $candidate -Settings @{
            language = 'en-US'
            autoErrorDetectionEnabled = $false
            agentSessionManagementEnabled = $false
            firstWindowPreference = 'defaultProfile'
            defaultProfile = '{0caa0dad-35be-5f56-a8ff-afceeeaa6101}'
            disabledProfileSources = @('Windows.Terminal.Wsl', 'Microsoft.WSL')
            profiles = @{ list = @(
                @{ guid = '{0caa0dad-35be-5f56-a8ff-afceeeaa6101}'; commandline = 'cmd.exe /d' }
            ) }
        } | Out-Null
        $settings = Get-WtSettingsObject -App $candidate
        if ($settings -and $settings.PSObject.Properties.Name -contains 'automaticallyInstallUpdates') {
            $settings.PSObject.Properties.Remove('automaticallyInstallUpdates')
            $settings | ConvertTo-Json -Depth 64 | Set-Content -LiteralPath $candidate.SettingsPath -Encoding utf8 -ErrorAction Stop
        }
        $settings = Get-WtSettingsObject -App $candidate
        if (-not $settings -or $settings.PSObject.Properties.Name -contains 'automaticallyInstallUpdates') {
            throw 'The default fixture requires a readable settings file with no automaticallyInstallUpdates key.'
        }

        # This suite owns the backup, including when launch fails before returning an app.
        $script:app = Start-Terminal -Package $package -PassFre $true -Backup $false -CleanSettings $false
        Open-WtSettings -App $script:app -TimeoutSec 20 | Out-Null
        Invoke-SettingsNav -App $script:app -NavItem 'LaunchNavItem' | Out-Null
    }

    AfterAll {
        try {
            if ($script:app) { Stop-Terminal -App $script:app -RestoreSettings $false }
        }
        finally {
            if ($script:configBackedUp) {
                # Private packages require a quiet window; this check never closes their processes.
                Stop-StaleItInstances -App $script:candidate
                foreach ($path in $script:originalConfig.Keys) {
                    if ($null -eq $script:originalConfig[$path] -and (Test-Path -LiteralPath $path)) {
                        Remove-Item -LiteralPath $path -Force -ErrorAction Stop
                    }
                }
                Restore-WtConfig -App $script:candidate
                foreach ($path in $script:originalConfig.Keys) {
                    $actual = if (Test-Path -LiteralPath $path) {
                        (Get-FileHash -LiteralPath $path -Algorithm SHA256 -ErrorAction Stop).Hash
                    }
                    else { $null }
                    $actual | Should -Be $script:originalConfig[$path] -Because 'teardown must restore the original settings and state bytes or absence'
                }
            }
        }
    }

    It 'Existing-user automatic updates default off and persist both explicit choices' {
        $toggle = 'AutomaticallyInstallUpdatesToggle'
        Test-UiElementExists -App $script:app -Selector $toggle -TimeoutSec 8 | Should -BeTrue
        (Get-UiElement -App $script:app -Selector $toggle).toggleState | Should -Be 'off'
        $tree = Get-UiTree -App $script:app -Depth 20
        $tree | Should -Match 'Automatically install updates'
        Save-UiScreenshot -App $script:app -Path (Join-Path $artifact 'automatic-update-settings-raw.png') | Out-Null

        foreach ($enabled in @($true, $false)) {
            Invoke-UiElement -App $script:app -Selector $toggle | Out-Null
            Invoke-UiElement -App $script:app -Selector 'SaveButton' | Out-Null
            Wait-Until -TimeoutSec 8 -Because "the new opt-in to persist as $enabled" -Condition {
                $settings = Get-WtSettingsObject -App $script:app
                $settings.automaticallyInstallUpdates -is [bool] -and $settings.automaticallyInstallUpdates -eq $enabled
            } | Out-Null
            Assert-Setting -App $script:app -Key 'automaticallyInstallUpdates' -Value $enabled
        }
        $cacheRecord = Join-Path (Split-Path $script:app.LogRootDir) 'updates\verified-update.json'
        Test-Path -LiteralPath $cacheRecord | Should -BeFalse -Because 'a private Dev package is not eligible even after explicit consent'
    }
}
