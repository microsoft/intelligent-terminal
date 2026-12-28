#Requires -Modules @{ ModuleName='Pester'; ModuleVersion='5.0.0' }

Describe 'WTA worker shutdown' -Tag 'Feature', 'WtaReadWorkers' {
    It 'does not activate a closed Dev server even with a stale listening signal' {
        Import-Module (Join-Path $PSScriptRoot '..\ItE2E\ItE2E.psd1') -Force
        if ((Get-ItTestPackage) -ne 'Dev') { throw 'This test requires the Dev package.' }
        $app = Resolve-ItApp -Package Dev
        Assert-WtPackageInactive -App $app
        $clsid = 'D5B7C9E1-4F6A-4B8C-D9E0-F1A2B3C4D5E6'
        $created = $false
        $signal = [Threading.EventWaitHandle]::new($true, 'ManualReset', "Local\WT.Protocol.Listening.$clsid", [ref]$created)
        $child = $null
        try {
            $created | Should -BeTrue
            $info = [Diagnostics.ProcessStartInfo]::new($app.WtcliPath)
            $info.Environment['WT_COM_CLSID'] = "{$clsid}"
            $info.Arguments = "--json read-worker --kind ownership --parent-pid $PID"
            $info.UseShellExecute = $false
            $info.RedirectStandardInput = $info.RedirectStandardOutput = $true
            $child = [Diagnostics.Process]::Start($info)
            $child.StandardInput.WriteLine('1')
            $child.StandardInput.Close()
            $line = $child.StandardOutput.ReadLineAsync()
            $child.WaitForExit(10000) | Should -BeTrue
            $reply = $line.Result | ConvertFrom-Json
            $reply.id | Should -Be 1
            $reply.error | Should -BeTrue
            Assert-WtPackageInactive -App $app
        } finally {
            $signal.Dispose()
            if ($child) {
                if (!$child.HasExited) { $child.Kill() }
                $child.Dispose()
            }
        }
    }
}
