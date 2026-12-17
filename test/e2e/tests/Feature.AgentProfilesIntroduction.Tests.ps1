#Requires -Modules @{ ModuleName='Pester'; ModuleVersion='5.0.0' }

Describe 'Agent profiles introduction' -Tag 'Feature', 'AgentProfilesIntroduction' {
    BeforeAll {
        Import-Module (Join-Path $PSScriptRoot '..\ItE2E\ItE2E.psd1') -Force
        Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes
        if (-not ('ItE2E.IntroductionWindowMove' -as [type])) {
            Add-Type -Path (Join-Path $PSScriptRoot 'helpers\IntroductionWindowMove.cs') -ReferencedAssemblies @(
                'System.Threading.dll', 'System.Threading.Thread.dll', 'Microsoft.Win32.Primitives.dll'
            )
        }
        if (-not (Test-WinAppAvailable)) { throw 'The real UI fixture requires winapp; run test\e2e\bootstrap.ps1 first.' }
        $script:package = Get-ItTestPackage
        if ($script:package -notlike 'IntelligentTerminal.Worktree.*' -and
            -not ($script:package -in @('Dev', 'IntelligentTerminal_rd9vj3e6a2mbr') -and
                $env:ITE2E_ALLOW_DEV_TOOLTIP_FIXTURE -eq '1')) {
            throw 'Use an isolated worktree package, or explicitly authorize replacing Dev configuration with ITE2E_ALLOW_DEV_TOOLTIP_FIXTURE=1. Store is never a target.'
        }

        function Find-IntroductionElement([string]$Id, [switch]$IncludeOffscreen) {
            $condition = [Windows.Automation.PropertyCondition]::new(
                [Windows.Automation.AutomationElement]::AutomationIdProperty, $Id)
            $processCondition = [Windows.Automation.PropertyCondition]::new(
                [Windows.Automation.AutomationElement]::ProcessIdProperty, [int]$script:app.Pid)
            foreach ($window in [Windows.Automation.AutomationElement]::RootElement.FindAll(
                [Windows.Automation.TreeScope]::Children, $processCondition)) {
                foreach ($element in $window.FindAll([Windows.Automation.TreeScope]::Subtree, $condition)) {
                    if ($IncludeOffscreen -or (-not $element.Current.IsOffscreen -and $element.Current.BoundingRectangle.Width -gt 0)) {
                        return $element
                    }
                }
            }
        }

        function Open-IntroductionSettings {
            Open-WtSettings -App $script:app -TimeoutSec 15 | Out-Null
            Wait-Until -TimeoutSec 15 -Because 'the real Settings navigation' -Condition {
                Find-IntroductionElement 'SettingsNav'
            } | Out-Null
        }

        function Resize-IntroductionWindow([double]$Width, [double]$Height) {
            $window = [Windows.Automation.AutomationElement]::FromHandle([IntPtr][long]$script:app.Hwnd)
            $window.GetCurrentPattern([Windows.Automation.WindowPattern]::Pattern).SetWindowVisualState(
                [Windows.Automation.WindowVisualState]::Normal)
            $window.GetCurrentPattern([Windows.Automation.TransformPattern]::Pattern).Resize($Width, $Height)
        }

        function Open-IntroductionNavigation {
            $toggle = Find-IntroductionElement 'TogglePaneButton'
            $pane = Find-IntroductionElement 'PaneRoot'
            if ($pane.Current.BoundingRectangle.Width -lt 3 * $toggle.Current.BoundingRectangle.Width) {
                $toggle.GetCurrentPattern([Windows.Automation.InvokePattern]::Pattern).Invoke()
            }
            Wait-Until -TimeoutSec 5 -Because 'the user-expanded navigation pane' -Condition {
                (Find-IntroductionElement 'PaneRoot').Current.BoundingRectangle.Width -gt
                    3 * (Find-IntroductionElement 'TogglePaneButton').Current.BoundingRectangle.Width
            } | Out-Null
        }

        function Show-IntroductionProfilesHeader {
            Open-IntroductionNavigation
            $defaults = Find-IntroductionElement 'BaseLayerMenuItem' -IncludeOffscreen
            $defaults | Should -Not -BeNullOrEmpty
            $defaults.GetCurrentPattern([Windows.Automation.ScrollItemPattern]::Pattern).ScrollIntoView()
        }

        function Close-IntroductionNavigation {
            $toggle = Find-IntroductionElement 'TogglePaneButton'
            if ((Find-IntroductionElement 'PaneRoot').Current.BoundingRectangle.Width -gt
                3 * $toggle.Current.BoundingRectangle.Width) {
                $toggle.GetCurrentPattern([Windows.Automation.InvokePattern]::Pattern).Invoke()
            }
            Wait-Until -TimeoutSec 5 -Because 'the user-collapsed navigation' -Condition {
                (Find-IntroductionElement 'PaneRoot').Current.BoundingRectangle.Width -lt
                    3 * (Find-IntroductionElement 'TogglePaneButton').Current.BoundingRectangle.Width
            } | Out-Null
        }

        function Assert-IntroductionNavigationUnchanged {
            # Minimal navigation removes its scroll subtree from UIA while closed.
            $scrollElement = Find-IntroductionElement 'MenuItemsScrollViewer' -IncludeOffscreen
            $scroll = if ($scrollElement) {
                $scrollElement.GetCurrentPattern([Windows.Automation.ScrollPattern]::Pattern)
            }
            $offset = if ($scroll) { $scroll.Current.VerticalScrollPercent }
            (Test-Until -TimeoutSec 3 -Condition {
                $pane = Find-IntroductionElement 'PaneRoot'
                ($pane -and $pane.Current.BoundingRectangle.Width -gt
                    3 * (Find-IntroductionElement 'TogglePaneButton').Current.BoundingRectangle.Width) -or
                ($scroll -and $scroll.Current.VerticalScrollPercent -ne $offset) -or
                (Find-IntroductionElement 'AgentProfilesIntroductionTip')
            }) | Should -BeFalse -Because 'completed introductions must not reopen, expand, or scroll navigation'
        }
    }

    BeforeEach {
        $target = Resolve-ItApp -Package $script:package
        Assert-WtPackageInactive -App $target
        foreach ($path in @($target.SettingsPath, $target.StatePath)) {
            if ((Test-Path -LiteralPath "$path.e2ebak") -or (Test-Path -LiteralPath "$path.e2ebak.missing")) {
                throw "Another fixture owns a configuration backup: $path"
            }
        }
        $script:app = Start-Terminal -Package $script:package -State @{
            agentFreCompleted = $true
            sidebarIntroductionShown = $true
            agentProfilesIntroductionShown = $false
            featureRolloutId = '{00000000-0000-0000-0000-000000000001}'
            sidebarRolloutVersion = 1
            sidebarRolloutAssignment = 'Sidebar'
        } -Settings @{
            launchMode = 'maximized'
            startupActions = ''
            firstWindowPreference = 'defaultProfile'
            tabLayout = 'horizontal'
            defaultProfile = '{0caa0dad-35be-5f56-a8ff-afceeeaa6101}'
            acpCustomCommands = @('cmd.exe /c exit 0')
            autoErrorDetectionEnabled = $false
            agentSessionManagementEnabled = $false
            disabledProfileSources = @(
                'Windows.Terminal.PowershellCore', 'Windows.Terminal.Wsl',
                'Windows.Terminal.Azure', 'Windows.Terminal.VisualStudio',
                'Windows.Terminal.SSH', 'Microsoft.WSL'
            )
            profiles = @{ list = @(
                @{ guid = '{0caa0dad-35be-5f56-a8ff-afceeeaa6101}'; commandline = 'cmd.exe' }
                @{ guid = '{61c54bbd-c2c6-5271-96e7-009a87ff44bf}'; commandline = 'cmd.exe'; hidden = $true }
            ) }
        }
    }

    AfterEach {
        if ($script:app) {
            try {
                try {
                    if ($env:ITE2E_ARTIFACT_ROOT) {
                        Get-UiTree -App $script:app -Depth 16 |
                            Set-Content (Join-Path $env:ITE2E_ARTIFACT_ROOT "settings-$($script:app.Pid).txt")
                        Save-UiScreenshot -App $script:app -Path (Join-Path $env:ITE2E_ARTIFACT_ROOT "settings-$($script:app.Pid).png") | Out-Null
                    }
                }
                finally {
                    Stop-Terminal -App $script:app -RestoreSettings $false
                }
            }
            finally {
                Wait-Until -TimeoutSec 10 -Because 'all owned package processes to exit before restoring configuration' -Condition {
                    @(Get-WtProcessesForApp -App $script:app -IncludePackageExecutables).Count -eq 0
                } | Out-Null
                Assert-WtPackageInactive -App $script:app
                Restore-WtConfig -App $script:app
                $script:app = $null
            }
        }
    }

    It 'automatically presents once on Settings entry and stays complete after reopening and restarting' {
        Resize-IntroductionWindow 650 850
        Open-IntroductionSettings
        $tip = Wait-Until -TimeoutSec 15 -Because 'the visible Agent profiles introduction' -Condition {
            Find-IntroductionElement 'AgentProfilesIntroductionTip'
        }
        $tip.Current.BoundingRectangle.Height | Should -BeGreaterThan 0
        if ($env:ITE2E_ARTIFACT_ROOT) {
            Save-UiScreenshot -App $script:app -Path (Join-Path $env:ITE2E_ARTIFACT_ROOT 'visible-introduction.png') | Out-Null
        }
        (Test-Until -TimeoutSec 8 -IntervalSec 0.25 -Condition {
            (Get-WtStateObject -App $script:app).agentProfilesIntroductionShown -eq $true
        }) | Should -BeTrue -Because 'successful presentation, not clicking X, consumes the introduction'

        (Test-Until -TimeoutSec 3 -Condition {
            -not (Find-IntroductionElement 'AgentProfilesIntroductionTip')
        }) | Should -BeFalse -Because 'persisting shown must not close the current bubble'
        Close-IntroductionNavigation
        $window = [Windows.Automation.AutomationElement]::FromHandle([IntPtr][long]$script:app.Hwnd)
        $tabCondition = [Windows.Automation.PropertyCondition]::new(
            [Windows.Automation.AutomationElement]::ControlTypeProperty, [Windows.Automation.ControlType]::TabItem)
        $selected = @($window.FindAll([Windows.Automation.TreeScope]::Descendants, $tabCondition) | Where-Object {
            $_.GetCurrentPattern([Windows.Automation.SelectionItemPattern]::Pattern).Current.IsSelected
        })
        $selected.Count | Should -Be 1
        $buttonCondition = [Windows.Automation.PropertyCondition]::new(
            [Windows.Automation.AutomationElement]::ControlTypeProperty, [Windows.Automation.ControlType]::Button)
        $close = $selected[0].FindFirst([Windows.Automation.TreeScope]::Descendants, $buttonCondition)
        $close.GetCurrentPattern([Windows.Automation.InvokePattern]::Pattern).Invoke()
        (Test-Until -TimeoutSec 5 -Condition { -not (Find-IntroductionElement 'SettingsNav') }) | Should -BeTrue
        Open-IntroductionSettings
        Assert-IntroductionNavigationUnchanged
        Show-IntroductionProfilesHeader
        (Test-Until -TimeoutSec 3 -Condition {
            Find-IntroductionElement 'AgentProfilesIntroductionTip'
        }) | Should -BeFalse
        (Get-WtStateObject -App $script:app).agentProfilesIntroductionShown | Should -BeTrue

        Stop-Terminal -App $script:app -RestoreSettings $false
        Wait-Until -TimeoutSec 10 -Because 'the owned process tree to exit before restart' -Condition {
            @(Get-WtProcessesForApp -App $script:app -IncludePackageExecutables).Count -eq 0
        } | Out-Null
        $script:app = Start-Terminal -Package $script:package -Backup $false -CleanSettings $false
        # The same fixture retains its original backup across the owned restart.
        $script:app.ConfigBackupOwned = $true
        Resize-IntroductionWindow 650 850
        Open-IntroductionSettings
        Assert-IntroductionNavigationUnchanged
        Show-IntroductionProfilesHeader
        (Test-Until -TimeoutSec 3 -Condition {
            Find-IntroductionElement 'AgentProfilesIntroductionTip'
        }) | Should -BeFalse -Because 'completion survives a process restart'
    }

    It 'retries when window movement closes the popup before presentation is confirmed' {
        Resize-IntroductionWindow 650 850
        $move = [ItE2E.IntroductionWindowMove]::new([int]$script:app.Pid, [long]$script:app.Hwnd)
        try {
            Open-IntroductionSettings
            Start-Sleep -Seconds 4
            (Get-WtStateObject -App $script:app).agentProfilesIntroductionShown |
                Should -BeFalse -Because 'interrupted presentation must not consume the introduction'
        }
        finally {
            $move.Dispose()
        }
        $move.Error | Should -BeNullOrEmpty
        $move.Moves | Should -BeGreaterThan 0
        Find-IntroductionElement 'HeaderText' | Should -Not -BeNullOrEmpty
        (Test-Until -TimeoutSec 15 -Condition {
            (Get-WtStateObject -App $script:app).agentProfilesIntroductionShown -eq $true
        }) | Should -BeTrue -Because 'external popup closure must release the claim and allow another presentation'
        Find-IntroductionElement 'AgentProfilesIntroductionTip' | Should -Not -BeNullOrEmpty
    }

    It 'automatically expands and positions collapsed navigation only before completion' {
        Resize-IntroductionWindow 650 850
        Open-IntroductionSettings
        Wait-Until -TimeoutSec 15 -Because 'automatic initial navigation and introduction' -Condition {
            Find-IntroductionElement 'AgentProfilesIntroductionTip'
        } | Out-Null
        (Test-Until -TimeoutSec 8 -Condition {
            (Get-WtStateObject -App $script:app).agentProfilesIntroductionShown
        }) | Should -BeTrue
        Find-IntroductionElement 'HeaderText' | Should -Not -BeNullOrEmpty

        Close-IntroductionNavigation
        Assert-IntroductionNavigationUnchanged
    }

    It 'recovers an unconfirmed introduction when resizing to <Mode> navigation' -TestCases @(
        @{ Mode = 'compact'; Width = 850 }
        @{ Mode = 'minimal'; Width = 520 }
    ) {
        param($Mode, $Width)
        $dpi = [ItE2E.IntroductionWindowMove]::GetDpiForWindow([IntPtr][long]$script:app.Hwnd)
        $dpi | Should -BeGreaterThan 0
        $scale = $dpi / 96.0
        Resize-IntroductionWindow 650 850
        $move = [ItE2E.IntroductionWindowMove]::new([int]$script:app.Pid, [long]$script:app.Hwnd)
        try {
            $move.Resize([int](1300 * $scale), 650)
            Open-IntroductionSettings
            Wait-Until -TimeoutSec 15 -Because 'the initial automatic reveal and scroll' -Condition {
                Find-IntroductionElement 'HeaderText'
            } | Out-Null
            (Find-IntroductionElement 'SettingsNav').Current.BoundingRectangle.Width |
                Should -BeGreaterThan (1008 * $scale) -Because 'the initial navigation must use expanded display mode'
            (Get-WtStateObject -App $script:app).agentProfilesIntroductionShown | Should -BeFalse
            Resize-IntroductionWindow ($Width * $scale) 850
            Start-Sleep -Seconds 2
            (Get-WtStateObject -App $script:app).agentProfilesIntroductionShown | Should -BeFalse
        }
        finally {
            $move.Dispose()
        }
        $move.Error | Should -BeNullOrEmpty
        (Test-Until -TimeoutSec 15 -Condition {
            (Get-WtStateObject -App $script:app).agentProfilesIntroductionShown -eq $true
        }) | Should -BeTrue -Because 'responsive pane closure must allow the initial reveal to retry'
        Find-IntroductionElement 'AgentProfilesIntroductionTip' | Should -Not -BeNullOrEmpty
    }

    It 'does not recover a manually collapsed unconfirmed introduction when resizing' {
        Resize-IntroductionWindow 1100 850
        $move = [ItE2E.IntroductionWindowMove]::new([int]$script:app.Pid, [long]$script:app.Hwnd)
        try {
            Open-IntroductionSettings
            Wait-Until -TimeoutSec 15 -Because 'the initial automatic reveal and scroll' -Condition {
                Find-IntroductionElement 'HeaderText'
            } | Out-Null
            Close-IntroductionNavigation
            (Get-WtStateObject -App $script:app).agentProfilesIntroductionShown | Should -BeFalse
        }
        finally {
            $move.Dispose()
        }
        $move.Error | Should -BeNullOrEmpty
        Assert-IntroductionNavigationUnchanged
        Resize-IntroductionWindow 650 850
        Assert-IntroductionNavigationUnchanged
        (Get-WtStateObject -App $script:app).agentProfilesIntroductionShown | Should -BeFalse
    }

    It 'automatically scrolls the offscreen profiles header into view on first entry' {
        Resize-IntroductionWindow 1250 430
        Open-IntroductionSettings
        Wait-Until -TimeoutSec 15 -Because 'the automatically positioned introduction in a short window' -Condition {
            Find-IntroductionElement 'AgentProfilesIntroductionTip'
        } | Out-Null
        Find-IntroductionElement 'HeaderText' | Should -Not -BeNullOrEmpty
        $scrollElement = Find-IntroductionElement 'MenuItemsScrollViewer'
        $scroll = $scrollElement.GetCurrentPattern([Windows.Automation.ScrollPattern]::Pattern)
        $scroll.Current.VerticallyScrollable | Should -BeTrue
        $scroll.Current.VerticalScrollPercent | Should -BeGreaterThan 0
        (Test-Until -TimeoutSec 8 -Condition {
            (Get-WtStateObject -App $script:app).agentProfilesIntroductionShown
        }) | Should -BeTrue
    }
}
