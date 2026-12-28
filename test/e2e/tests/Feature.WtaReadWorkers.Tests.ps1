#Requires -Modules @{ ModuleName='Pester'; ModuleVersion='5.0.0' }

Describe 'WTA read-only workers' -Tag 'Feature', 'WtaReadWorkers' {
    BeforeAll {
        Import-Module (Join-Path $PSScriptRoot '..\ItE2E\ItE2E.psd1') -Force
        $package = Get-ItTestPackage
        if ($package -eq 'Store') { throw 'Use a Dev deployment with the matching protocol proxy.' }
        $script:app = $null
        Assert-WtPackageInactive -App (Resolve-ItApp -Package $package)
        $script:app = Start-Terminal -Package $package -Settings @{
            startupActions = ''; firstWindowPreference = 'defaultProfile'
            windowingBehavior = 'useNew'; 'warning.confirmOnClose' = 'never'
        }
        $script:master = Get-WtaMasterPipe -App $script:app
        $script:pane = Get-ActivePane -App $script:app

        function Start-ReadWorker([string]$Kind, [int]$Owner = $PID) {
            $info = [Diagnostics.ProcessStartInfo]::new($script:app.WtcliPath)
            $info.UseShellExecute = $false
            $info.RedirectStandardInput = $true
            $info.RedirectStandardOutput = $true
            $info.Environment['WT_COM_CLSID'] = $script:app.ComClsid
            $info.Arguments = "--json read-worker --kind $Kind --parent-pid $Owner"
            [Diagnostics.Process]::Start($info)
        }

        function Invoke-ReadWorker($Process, [int]$Sequence) {
            $Process.StandardInput.WriteLine($Sequence)
            $line = $Process.StandardOutput.ReadLineAsync()
            if (!$line.Wait(5000) -or !$line.Result) { throw 'Missing read-worker response' }
            $frame = $line.Result | ConvertFrom-Json
            $frame.id | Should -Be $Sequence
            $frame.PSObject.Properties.Name | Should -Contain 'result'
            $frame.result
        }

        function Stop-ReadWorker($Process) {
            $Process.StandardInput.Close()
            if (!$Process.WaitForExit(3000)) { $Process.Kill(); throw 'Worker did not exit on EOF' }
            $Process.Dispose()
        }
    }

    AfterAll {
        if ($script:app) { Stop-Terminal -App $script:app }
    }

    It 'matches the one-shot catalog and responds repeatedly on the same pipes' {
        $worker = Start-ReadWorker catalog
        try {
            $expected = Invoke-WtCli -App $script:app -Arguments @('get-settings', '--custom-acp-commands')
            foreach ($i in 1..3) {
                $actual = Invoke-ReadWorker $worker $i
                if (($actual | ConvertTo-Json -Compress) -cne ($expected | ConvertTo-Json -Compress)) {
                    throw 'Worker and one-shot catalog differ'
                }
            }
        } finally { Stop-ReadWorker $worker }
    }

    It 'matches individual pane context after splitting and closing a pane' {
        $worker = Start-ReadWorker ownership
        try {
            $split = Split-WtPane -App $script:app -SessionId $script:pane.session_id -Command 'cmd.exe /d'
            $split.session_id | Should -Not -BeNullOrEmpty
            $owners = @(Invoke-ReadWorker $worker 1)
            foreach ($id in @($script:pane.session_id, $split.session_id)) {
                $prior = Invoke-WtCli -App $script:app -Arguments @('get-pane-context', '--max-lines', '0', '--max-chars', '0', '--target', $id)
                $row = @($owners | Where-Object session_id -EQ $id)
                $row.Count | Should -Be 1
                $row[0].window_id | Should -Be $prior.pane.window_id
                $row[0].is_background_tab | Should -Be $prior.pane.is_background_tab
            }
            Close-WtPane -App $script:app -SessionId $split.session_id
            Wait-Until -TimeoutSec 10 -Because 'the closed pane leaves the snapshot' -Condition {
                $rows = @(Invoke-ReadWorker $worker 2)
                $rows.session_id -contains $script:pane.session_id -and $rows.session_id -notcontains $split.session_id
            } | Out-Null
        } finally { Stop-ReadWorker $worker }
    }

    It 'exits when its owner dies even while stdin stays open' {
        $owner = Start-ReadWorker catalog
        try {
            $child = Start-ReadWorker ownership $owner.Id
            try {
                Invoke-ReadWorker $child 1 | Out-Null
                $owner.Kill()
                $child.WaitForExit(5000) | Should -BeTrue
            } finally { Stop-ReadWorker $child }
        } finally { Stop-ReadWorker $owner }
    }

    It 'reuses the same master workers across catalog ticks and sessions/list calls' {
        $id = [guid]::NewGuid().ToString()
        $paneId = $script:pane.session_id
        $hook = @{
            cli_source = 'copilot'; agent_session_id = $id
            event = 'agent.session.start'; pane_id = $paneId; payload = @{ cwd = $env:TEMP }
        } | ConvertTo-Json -Depth 5 -Compress
        Invoke-WtCli -App $script:app -Arguments @('send-event', '-p', $paneId, '-e', 'agent.session.start', $hook) | Out-Null
        $list = @('sessions', 'list', '--json', '--master', $script:master, '--include-status', '--origin', 'all')
        Wait-Until -TimeoutSec 20 -Because 'the test session has a window owner' -Condition {
            $snapshot = Invoke-Wta -App $script:app -Arguments $list
            @($snapshot.sessions | Where-Object { $_.session_id -eq $id -and $_.owner_window_id -eq $script:pane.window_id }).Count -eq 1
        } | Out-Null
        $master = @(Get-CimInstance Win32_Process -Filter "ParentProcessId=$($script:app.Pid) AND Name='wta.exe'" |
            Where-Object { $_.ExecutablePath -eq $script:app.WtaPath -and $_.CommandLine -match '^\s*(?:"[^"]+"|\S+)\s+--master\s' })
        $master.Count | Should -Be 1
        $workers = {
            Get-CimInstance Win32_Process -Filter "ParentProcessId=$($master[0].ProcessId) AND Name='wtcli.exe'" |
                Where-Object { $_.ExecutablePath -eq $script:app.WtcliPath -and $_.CommandLine -match '\sread-worker\s' } |
                Sort-Object ProcessId | ForEach-Object ProcessId
        }
        $initial = @(& $workers)
        $initial.Count | Should -Be 2
        $watch = [Diagnostics.Stopwatch]::StartNew()
        do {
            $snapshot = Invoke-Wta -App $script:app -Arguments $list
            ($snapshot.sessions | Where-Object session_id -EQ $id).owner_window_id | Should -Be $script:pane.window_id
        } while ($watch.Elapsed.TotalSeconds -lt 6)
        (@(& $workers) -join ',') | Should -Be ($initial -join ',')
    }
}
