#Requires -Modules @{ ModuleName='Pester'; ModuleVersion='5.0.0' }

BeforeDiscovery {
    $repoRoot = (Resolve-Path (Join-Path $PSScriptRoot '..\..\..')).Path
    $settingsResources = Join-Path $repoRoot 'src\cascadia\TerminalSettingsEditor\Resources'
    $cases = @(Get-ChildItem -LiteralPath $settingsResources -Directory |
        ForEach-Object { @{ Locale = $_.Name } })
}

Describe 'Settings Tab Mode copy' -Tag 'Unit' {
    BeforeAll {
        $repoRoot = (Resolve-Path (Join-Path $PSScriptRoot '..\..\..')).Path
        $settingsResources = Join-Path $repoRoot 'src\cascadia\TerminalSettingsEditor\Resources'
    }

    It 'localizes the Tab Mode controls in <Locale>' -TestCases $cases {
        param($Locale)

        $settingsPath = Join-Path $settingsResources "$Locale\Resources.resw"
        (Test-Path -LiteralPath $settingsPath) | Should -BeTrue

        [xml]$settings = Get-Content -LiteralPath $settingsPath -Raw
        foreach ($key in 'Globals_TabLayout.Header', 'Globals_TabLayout.HelpText', 'Globals_TabLayoutVertical.Content', 'Globals_TabLayoutHorizontal.Content') {
            $entry = @($settings.root.data | Where-Object name -eq $key)
            $entry | Should -HaveCount 1
            $entry[0].value | Should -Not -BeNullOrEmpty
        }
    }
}
