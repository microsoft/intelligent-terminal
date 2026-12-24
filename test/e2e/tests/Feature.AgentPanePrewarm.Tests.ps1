#Requires -Modules @{ ModuleName='Pester'; ModuleVersion='5.0.0' }
# The fixture logs physical ACP requests. A pooled CLI initialized by history
# discovery is not a pane helper and does not count as a conversation.
BeforeDiscovery {
    Import-Module (Join-Path $PSScriptRoot '..\ItE2E\ItE2E.psd1') -Force
    $script:ready = (Test-WinAppAvailable) -and (Get-Command pwsh -ErrorAction SilentlyContinue)
}

Describe 'Feature: agent pane preloading' -Tag 'Feature', 'AgentPanePrewarm' -Skip:(-not $script:ready) {
    BeforeAll {
        Import-Module (Join-Path $PSScriptRoot '..\ItE2E\ItE2E.psd1') -Force
        $script:fixture = (Resolve-Path (Join-Path $PSScriptRoot '..\fixtures\Mock-AcpInteractionAgent.ps1')).Path
        $script:package = Get-ItTestPackage
        $script:target = Resolve-ItApp -Package $script:package
        $root = if ($env:ITE2E_ARTIFACT_ROOT) { $env:ITE2E_ARTIFACT_ROOT } else { Join-Path $PSScriptRoot '..\artifacts' }
        $script:run = New-Item -Type Directory -Path (Join-Path $root ('prewarm-' + [guid]::NewGuid().ToString('N'))) -Force
        function Get-MasterCount {
            @(Get-CimInstance Win32_Process -Filter "Name='wta.exe' AND ParentProcessId=$($script:app.Pid)" |
                Where-Object { $_.ExecutablePath -eq $script:app.WtaPath -and $_.CommandLine -match '^\s*(?:"[^"]+"|\S+)\s+--master\s+' }).Count
        }
        function Get-HelperCount {
            @(Get-CimInstance Win32_Process -Filter "Name='wta.exe' AND ParentProcessId=$($script:app.Pid)" |
                Where-Object { $_.ExecutablePath -eq $script:app.WtaPath -and $_.CommandLine -match '--connect-master\b' }).Count
        }
        function Get-RequestCount([string]$Method) {
            @(Select-String -LiteralPath $script:log -Pattern ('\|' + [regex]::Escape($Method) + '\|')).Count
        }
        function Start-PrewarmTest([hashtable]$Overrides, [string]$RestoreSession) {
            Assert-WtPackageInactive -App $script:target
            $script:log = (New-Item -Type File -Path (Join-Path $script:run ([guid]::NewGuid().ToString('N') + '.log'))).FullName
            $invocation = "& '{0}' -LogPath '{1}'" -f $script:fixture.Replace("'", "''"), $script:log.Replace("'", "''")
            $profile = [guid]::NewGuid().ToString('B')
            $state = @{
                featureRolloutId = '{00000000-0000-0000-0000-000000000001}'
                sidebarRolloutVersion = 1; sidebarRolloutAssignment = 'Sidebar'
                sidebarIntroductionShown = $true; sidebarLayoutMigrationCompleted = $true
            }
            if ($RestoreSession) {
                $history = Join-Path $script:run 'history.json'
                @{ sessions = @(@{ sessionId = $RestoreSession; cwd = $script:run.FullName }); releasePath = $script:log } |
                    ConvertTo-Json -Depth 4 | Set-Content -LiteralPath $history
                $invocation += " -SidebarHistoryFixturePath '$($history.Replace("'", "''"))'"
            }
            $settings = @{
                acpAgent = 'custom:prewarm-fixture'
                acpCustomCommand = 'pwsh -NoProfile -EncodedCommand ' + [Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes($invocation))
                agentSessionManagementEnabled = $false
                firstWindowPreference = 'defaultProfile'; startupActions = ''; 'warning.confirmOnClose' = 'never'
                defaultProfile = $profile
                profiles = @{ list = @(@{
                    guid = $profile; name = 'Prewarm shell'; commandline = 'pwsh.exe -NoLogo -NoProfile'
                    environment = @{ PATH = "$($script:target.InstallLocation);$env:PATH"; WTCLI_PATH = $script:target.WtcliPath; WT_WTCLI_PATH = $script:target.WtcliPath }
                }) }
            } + $Overrides
            if ($RestoreSession) {
                $settings.firstWindowPreference = 'persistedLayoutAndContent'
                $command = '"wta.exe" --initial-view chat --agent-backend host:custom:pwsh --agent-custom-command "{0}"' -f $settings.acpCustomCommand
                $state.persistedWindowLayouts = @(@{ tabLayout = @(
                    @{ action = 'newTab'; profile = $profile }
                    @{ action = 'splitPane'; type = 'agentStashed'; split = 'right'; size = 0.5; commandline = $command }
                    @{ action = 'newTab'; profile = $profile }
                    @{
                        action = 'splitPane'; type = 'agentStashed'; split = 'right'; size = 0.5
                        commandline = "$command --initial-load-session-id $RestoreSession"; startingDirectory = $script:run.FullName
                    }
                ) })
            }
            $script:app = Start-Terminal -Package $script:package -PassFre $true -Settings $settings -State $state
        }
    }
    BeforeEach { $script:app = $null }
    AfterEach {
        if ($script:app) {
            Stop-Terminal -App $script:app -RestoreSettings $false
            Wait-Until -TimeoutSec 30 -Because 'the owned package to finish closing' -Condition {
                try { Assert-WtPackageInactive -App $script:app; $true } catch { $false }
            } | Out-Null
            Assert-WtPackageInactive -App $script:app
            Restore-WtConfig -App $script:app
        }
    }

    It 'Preloads one hidden helper per eligible tab when enabled' {
        Start-PrewarmTest @{ agentPanePrewarmEnabled = $true }
        $seen = @()
        foreach ($index in 1..5) {
            if ($index -gt 1) {
                $shell = New-WtTab -App $script:app -Title "shell-$index"
                Set-WtPaneFocus -App $script:app -SessionId $shell.session_id
            }
            $session = Wait-NewAgentPaneSession -App $script:app -ExcludePaneSessionId $seen -TimeoutSec 45
            $session.AcpSessionId | Should -Not -BeNullOrEmpty
            $seen += $session.PaneSessionId
        }
        Get-MasterCount | Should -Be 1
        Get-HelperCount | Should -Be 5
        Get-RequestCount 'session/new' | Should -Be 5
        Test-UiElementExists -App $script:app -Selector AgentLabelText -TimeoutSec 1 | Should -BeFalse
    }

    It 'Creates no helpers for five visited tabs until first use, then reuses the same session' {
        Start-PrewarmTest @{ agentPanePrewarmEnabled = $false; showAgentBottomBar = $true }
        $shells = @((Get-ActivePane -App $script:app)) + @(1..4 | ForEach-Object { New-WtTab -App $script:app -Title "shell-$_" })
        foreach ($shell in $shells) { Set-WtPaneFocus -App $script:app -SessionId $shell.session_id }
        Get-MasterCount | Should -Be 0 -Because 'the default Rich Tab fields must not start the service'
        Get-HelperCount | Should -Be 0
        Get-RequestCount 'session/new' | Should -Be 0
        Invoke-UiElement -App $script:app -Selector AgentToggleButton | Out-Null
        $session = Wait-NewAgentPaneSession -App $script:app -TimeoutSec 45
        Wait-UiElement -App $script:app -Selector AgentLabelText -TimeoutSec 15 | Out-Null
        Stop-AgentPane -App $script:app | Out-Null
        Test-UiElementExists -App $script:app -Selector AgentLabelText -TimeoutSec 2 | Should -BeFalse
        Open-AgentPane -App $script:app | Out-Null
        $restored = Get-AgentPaneSession -App $script:app -PaneSessionId $session.PaneSessionId
        $restored.HelperProcessId | Should -Be $session.HelperProcessId
        $restored.AcpSessionId | Should -Be $session.AcpSessionId
        Get-HelperCount | Should -Be 1
        Get-RequestCount 'session/new' | Should -Be 1
    }

    It 'Starts one shared registry for a native profile without opening an assistant' {
        Start-PrewarmTest @{ agentPanePrewarmEnabled = $false; sidebarSessionAutoDiscoveryEnabled = $false }
        Get-MasterCount | Should -Be 0
        $command = '"{0}" -NoProfile -NoLogo -NoExit' -f (Get-Command pwsh.exe).Source
        $pane = Invoke-WtCli -App $script:app -Arguments @(
            'new-tab', '--window-id', [string]$script:app.WindowId, '--agent-provider', 'copilot', '--command', $command)
        $pipe = Get-WtaMasterPipe -App $script:app
        Wait-Until -TimeoutSec 25 -Because 'the native pane is admitted after listener readiness' -Condition {
            $snapshot = Invoke-Wta -App $script:app -Arguments @('sessions', 'list', '--master', $pipe, '--json', '--include-status')
            @($snapshot.pane_statuses | Where-Object {
                $_.provider_id -eq 'copilot' -and [guid]$_.pane_id -eq [guid]$pane.session_id
            }).Count -eq 1
        } | Out-Null
        Get-MasterCount | Should -Be 1
        Get-HelperCount | Should -Be 0
        Get-RequestCount 'session/new' | Should -Be 0
    }

    It 'Restores a saved conversation without starting an empty hidden pane or a new session' {
        $saved = [guid]::NewGuid().ToString()
        Start-PrewarmTest @{ agentPanePrewarmEnabled = $false } -RestoreSession $saved
        # Observe the physical session/load, not the new-session journal.
        Wait-Until -TimeoutSec 45 -Because 'the fixture to load the saved conversation' -Condition {
            Select-String -LiteralPath $script:log -SimpleMatch "|sidebar-load-completed|$saved" -Quiet
        } | Out-Null
        @(Get-WtTabs -App $script:app -WindowId $script:app.WindowId).Count | Should -Be 2
        Get-RequestCount 'sidebar-load-requested' | Should -Be 1
        Get-RequestCount 'sidebar-load-completed' | Should -Be 1
        Get-RequestCount 'session/new' | Should -Be 0
        Get-HelperCount | Should -Be 1
        Test-UiElementExists -App $script:app -Selector AgentLabelText -TimeoutSec 1 | Should -BeFalse
    }

    It 'Hands off the first failure once (automatic=<Automatic>, toolbar=<Bar>, shortcut=<Shortcut>)' -ForEach @(
        @{ Automatic = $false; Bar = $true; Shortcut = $false }, @{ Automatic = $true; Bar = $true; Shortcut = $false },
        @{ Automatic = $false; Bar = $false; Shortcut = $false }, @{ Automatic = $true; Bar = $false; Shortcut = $false },
        @{ Automatic = $false; Bar = $false; Shortcut = $true }
    ) {
        Start-PrewarmTest @{ agentPanePrewarmEnabled = $false; autoFixEnabled = $Automatic; showAgentBottomBar = $Bar }
        Get-MasterCount | Should -Be 0
        $shell = Get-ActivePane -App $script:app
        # -NoProfile does not report the shell or working directory needed for a fix.
        $context = '`e]9;9;`"$($PWD.Path)`"`a`e]9001;ShellType;pwsh;$($PSVersionTable.PSVersion)`a'
        $failure = '`e]133;A`a`e]133;B`atest-command`e]133;C`aPREWARM_FAILURE`e]133;D;7`a`e]133;A`a'
        Send-WtInput -App $script:app -SessionId $shell.session_id -Text ('[Console]::Write("' + $context + $failure + '")')
        Send-WtKeys -App $script:app -SessionId $shell.session_id -Keys @('Enter')
        if (-not $Automatic) {
            $button = if ($Bar) { 'DiagnosticsButton' } else { 'AutofixHintButton' }
            $other = if ($Bar) { 'AutofixHintButton' } else { 'DiagnosticsButton' }
            Wait-UiElement -App $script:app -Selector $button -TimeoutSec 20 | Out-Null
            Test-UiElementExists -App $script:app -Selector $other -TimeoutSec 1 | Should -BeFalse
            Get-MasterCount | Should -Be 0
            Get-HelperCount | Should -Be 0
            Get-RequestCount 'session/new' | Should -Be 0
            if ($Shortcut) {
                Set-WtSetting -App $script:app -Key showAgentBottomBar -Value $true | Out-Null
                Wait-UiElement -App $script:app -Selector DiagnosticsButton | Out-Null
                Wait-UiElement -App $script:app -Selector AutofixHintButton -Gone | Out-Null
                Set-WtSetting -App $script:app -Key showAgentBottomBar -Value $false | Out-Null
                Wait-UiElement -App $script:app -Selector AutofixHintButton | Out-Null
                Invoke-UiElement -App $script:app -Selector DismissAutofixHintButton | Out-Null
                Wait-UiElement -App $script:app -Selector AutofixHintButton -Gone | Out-Null
                Get-MasterCount | Should -Be 0
                try {
                    $focusable = Test-WtWindowKeyFocusable -App $script:app
                } catch {
                    $cause = $_.Exception.GetBaseException()
                    if ($cause -isnot [ComponentModel.Win32Exception] -or $cause.NativeErrorCode -ne 5) { throw }
                    Set-ItResult -Skipped -Because 'Windows denied access to the input desktop; cannot send the physical accelerator'
                    return
                }
                if (!$focusable) {
                    Set-ItResult -Skipped -Because 'The owned test window cannot take foreground for the physical accelerator'
                    return
                }
                Send-WtWindowKey -App $script:app -Vk 0xBE -Ctrl -Alt -RequireForeground | Out-Null
            } elseif (!$Bar) {
                Save-UiScreenshot -App $script:app -Path (Join-Path $script:run 'autofix-hint.png') | Out-Null
                Invoke-UiElement -App $script:app -Selector DismissAutofixHintButton | Out-Null
                Wait-UiElement -App $script:app -Selector $button -Gone | Out-Null
                Get-MasterCount | Should -Be 0
                Send-WtInput -App $script:app -SessionId $shell.session_id -Text ('[Console]::Write("' + $context + $failure + '")')
                Send-WtKeys -App $script:app -SessionId $shell.session_id -Keys @('Enter')
                Wait-UiElement -App $script:app -Selector $button | Out-Null
            }
            if (!$Shortcut) { Invoke-UiElement -App $script:app -Selector $button | Out-Null }
        }
        Wait-Until -TimeoutSec 45 -Because 'the owning helper to submit the fix' -Condition {
            (Get-RequestCount 'session/prompt') -gt 0
        } | Out-Null
        Test-UiElementExists -App $script:app -Selector AgentLabelText -TimeoutSec 3 | Should -Be (-not $Automatic)
        Get-HelperCount | Should -Be 1
        Get-RequestCount 'session/new' | Should -Be 1
        Get-MasterCount | Should -Be 1
        Get-RequestCount 'session/prompt' | Should -Be 1
    }
}
