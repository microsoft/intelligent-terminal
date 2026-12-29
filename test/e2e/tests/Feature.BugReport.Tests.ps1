#Requires -Modules @{ ModuleName='Pester'; ModuleVersion='5.0.0' }
# Release checklist §10 (C193) — the "Report a bug (collect logs)" command palette entry
# exports typed evidence, never the raw log tree or terminal contents.
#
# The command palette is a WT window surface reached by the Ctrl+Shift+P accelerator, so this needs
# the WT window to hold foreground (Send-WtWindowKey). In an agent-driven session the controlling
# terminal can steal foreground; when it can't be taken the case SKIPS (a foreground precondition)
# rather than failing flakily.

BeforeDiscovery { $script:Ready = [bool]((Get-AppxPackage | Where-Object { $_.Name -like '*IntelligentTerminal*' }) -and (Get-Command copilot -ErrorAction SilentlyContinue) -and (Get-Command winapp -ErrorAction SilentlyContinue)) }

Describe 'Feature §10 bug report zip (collect logs)' -Tag 'Feature' -Skip:(-not $script:Ready) {
    BeforeAll {
        Import-Module (Join-Path $PSScriptRoot '..\ItE2E\ItE2E.psd1') -Force
        $profileId = [guid]::NewGuid().ToString('B')
        $fixture = (Resolve-Path (Join-Path $PSScriptRoot '..\fixtures\Mock-AcpChatAgent.ps1')).Path
        $requests = Join-Path $TestDrive 'requests.log'
        $invocation = "& '$($fixture.Replace("'", "''"))' -LogPath '$($requests.Replace("'", "''"))'"
        $encoded = [Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes($invocation))
        $script:app = Start-Terminal -Package (Get-ItTestPackage) -PassFre $true -Settings @{
            acpAgent = 'custom:diagnosticfixture'
            acpCustomCommand = "pwsh.exe -NoLogo -NoProfile -NonInteractive -EncodedCommand $encoded"
            acpModel = ''
            autoFixEnabled = $false
            agentSessionManagementEnabled = $false
            defaultProfile = $profileId
            profiles = @{ list = @(@{
                guid = $profileId
                name = 'Diagnostic control'
                commandline = 'pwsh.exe -NoLogo -NoProfile -NoExit'
                shellIntegrationEnabled = $false
                'compatibility.reloadEnvironmentVariables' = $false
            }) }
        }
        $script:desktop = [Environment]::GetFolderPath('Desktop')
    }
    AfterAll { if ($script:app) { Stop-Terminal -App $script:app } }

    It 'Correlates startup and shell outcomes without command text or raw log files' {
        if (-not (Test-WtWindowKeyFocusable -App $script:app)) { Set-ItResult -Skipped -Because 'WT window cannot take foreground for the Ctrl+Shift+P command palette (competing foreground app)'; return }
        $pane = (Get-ActivePane -App $script:app).session_id
        Wait-AgentReady -App $script:app -TimeoutSec 45 | Should -BeTrue
        $marker = "private-$([guid]::NewGuid())"
        # Supply known OSC marks without installing shell integration into a user's profile.
        $emit = '[Console]::Write("`e]133;D;{0}`a")'
        Invoke-RunCommand -App $script:app -SessionId $pane -Command ("Write-Output '$marker'; " + ($emit -f 0)) | Out-Null
        Invoke-RunCommand -App $script:app -SessionId $pane -Command ($emit -f 7) | Out-Null
        (Test-UiElementExists -App $script:app -Selector DiagnosticsButton -TimeoutSec 10) | Should -BeTrue
        $before = @(Get-ChildItem $script:desktop -Filter 'intelligent-terminal-logs-*.zip' -ErrorAction SilentlyContinue | ForEach-Object FullName)

        # Open the command palette (Ctrl+Shift+P), run "Report a bug (collect logs)".
        $zip = $null
        for ($attempt = 0; $attempt -lt 3 -and -not $zip; $attempt++) {
            Set-WtWindowForeground -App $script:app | Out-Null
            Send-WtWindowKey -App $script:app -Vk 0x50 -Ctrl -Shift | Out-Null   # Ctrl+Shift+P
            if (-not (Test-Until -TimeoutSec 6 -IntervalSec 0.5 -Condition { Test-CommandPaletteOpen -App $script:app })) { continue }
            Set-UiValue -App $script:app -Selector '_searchBox' -Value 'Report a bug' | Out-Null
            Start-Sleep -Milliseconds 800
            Send-WtWindowKey -App $script:app -Vk 0x0D | Out-Null   # Enter -> run the command
            $zip = $null
            for ($i = 0; $i -lt 20 -and -not $zip; $i++) {
                Start-Sleep -Seconds 1
                $zip = Get-ChildItem $script:desktop -Filter 'intelligent-terminal-logs-*.zip' -ErrorAction SilentlyContinue |
                    Where-Object { $_.FullName -notin $before } | Select-Object -First 1 -ExpandProperty FullName
            }
        }
        if (-not $zip -and -not (Test-WtWindowKeyFocusable -App $script:app)) { Set-ItResult -Skipped -Because 'WT window could not take foreground for the command palette'; return }
        $zip | Should -Not -BeNullOrEmpty -Because 'the Report-a-bug command must create a logs zip on the Desktop'

        $z = [System.IO.Compression.ZipFile]::OpenRead($zip)
        try {
            $z.Entries.Count | Should -Be 3
            $files = @{}
            foreach ($entry in $z.Entries) {
                ($entry.FullName -cin @('collection-manifest.json', 'events/shell.jsonl', 'events/startup.jsonl')) | Should -BeTrue
                $reader = [IO.StreamReader]::new($entry.Open())
                try { $body = $reader.ReadToEnd() } finally { $reader.Dispose() }
                ($body.Contains($marker) -or $body.Contains([string]$pane) -or $body.Contains('[Console]')) | Should -BeFalse
                $body | Should -Not -Match 'EncodedCommand|diagnosticfixture|chat-fixture-|[0-9a-f]{8}-[0-9a-f]{4}-'
                $files[$entry.FullName] = $body
            }
            $manifest = $files['collection-manifest.json'] | ConvertFrom-Json
            $manifest.status | Should -Be 'partial'
            $manifest.covered | Should -Contain 'authentication'
            $manifest.firstRun.phase | Should -Be 'notRequired'
            $events = @($files['events/shell.jsonl'] -split '\r?\n' | Where-Object { $_ } | ConvertFrom-Json)
            $startup = @($files['events/startup.jsonl'] -split '\r?\n' | Where-Object { $_ } | ConvertFrom-Json)
            $manifest.schemaVersion | Should -Be 11
            $manifest.covered | Should -Contain 'windowHistory'
            $manifest.covered | Should -Contain 'uiTrail'
            $manifest.uiTrail.current.Count | Should -BeLessOrEqual 16
            $manifest.uiTrail.history.Count | Should -BeLessOrEqual 20
            $historyCount = 0
            foreach ($run in $manifest.uiTrail.history) {
                $run.events.Count | Should -BeLessOrEqual 16
                $historyCount += $run.events.Count
                $run.windows.Count | Should -BeLessOrEqual 2
                foreach ($window in $run.windows) {
                    $window.shell.Count | Should -BeLessOrEqual 16
                    $window.startup.Count | Should -BeLessOrEqual 130
                    $historyCount += $window.shell.Count + $window.startup.Count
                }
            }
            $manifest.covered | Should -Contain 'plannerContext'
            $startup.event | Should -Contain 'agentHost'
            $manifest.covered | Should -Contain 'autoFix'
            $manifest.covered | Should -Contain 'approvalLayout'
            $manifest.covered | Should -Contain 'masterHookReconciliation'
            $startup.event | Should -Contain 'hooksDisabled'
            $manifest.covered | Should -Contain 'providerHooks'
            $manifest.provider.unavailable | Should -Be 0
            $manifest.provider.missing | Should -Be 0
            $manifest.covered | Should -Contain 'sidebar'
            $manifest.sidebar.tabs | Should -Be 1
            $manifest.sidebar.events.event | Should -Contain 'tabAdded'
            $startup.event | Should -Contain 'helperStarted'
            $ready = @($startup | Where-Object event -eq 'uiReady')
            $ready.Count | Should -Be 1
            $ready[0].operation | Should -BeGreaterThan 0
            $chain = @($startup | Where-Object { $_.helper -eq $ready[0].helper -and $_.operation -eq $ready[0].operation })
            ($chain.event -join ',') | Should -Match 'pipeConnected,masterReceived,.*poolResolved,handshakeComplete,historyBootstrap(Received|Failed),sessionRequested,sessionCreated,uiReady'
            $manifest.startupMissingRecords | Should -Be 0
            ($events.Count + $startup.Count + $manifest.sidebar.events.Count + $manifest.provider.events.Count +
                $manifest.uiTrail.current.Count + $historyCount) | Should -Be $manifest.recordCount
            $completed = @($events | Where-Object event -eq 'shellCompletion')
            $completed.Count | Should -BeGreaterOrEqual 2
            $completed[-2].reportedStatus | Should -Be 'zero'
            $completed[-1].reportedStatus | Should -Be 'nonzero'
            $completed[-2].helper | Should -Be 'informational'
            $completed[-1].helper | Should -Be 'trigger'
            $observations = @($events | Where-Object event -eq 'detectedGroup')
            $observations[-1].visible | Should -BeTrue
            $observations[-1].pane | Should -Be $completed[-1].pane
            $observations[-1].completion | Should -Be $completed[-1].sequence
            $completed[-2].pane | Should -Be $completed[-1].pane
            $completed[-2].sequence | Should -BeLessThan $completed[-1].sequence
        } finally { $z.Dispose() }
        Remove-Item -LiteralPath $zip
    }
}
