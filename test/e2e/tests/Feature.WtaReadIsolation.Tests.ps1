#Requires -Modules @{ ModuleName='Pester'; ModuleVersion='5.0.0' }

Describe 'WTA read worker isolation' -Tag 'Feature', 'WtaReadWorkers' {
    BeforeAll {
        Import-Module (Join-Path $PSScriptRoot '..\ItE2E\ItE2E.psd1') -Force
        if ((Get-ItTestPackage) -ne 'Dev') { throw 'This test requires the Dev package.' }
        $script:app = $null
        Assert-WtPackageInactive -App (Resolve-ItApp -Package Dev)
        if (-not ('ItE2E.WorkerIsolation' -as [type])) {
            Add-Type @'
using System;
using System.ComponentModel;
using System.Runtime.InteropServices;
using Microsoft.Win32.SafeHandles;

namespace ItE2E {
    public static class WorkerIsolation {
        [DllImport("oleaut32.dll", PreserveSig=false)]
        static extern void GetActiveObject(ref Guid cls, IntPtr reserved, out IntPtr factory);
        [DllImport("ole32.dll", PreserveSig=false)]
        static extern void CoRegisterClassObject(ref Guid cls, IntPtr factory, uint context, uint flags, out uint cookie);
        [DllImport("ole32.dll", PreserveSig=false)]
        public static extern void CoRevokeClassObject(uint cookie);

        // Forward a fresh, runtime-only CLSID to the real Dev factory without publishing it in the ROT.
        public static uint Register(Guid original, Guid alias) {
            IntPtr factory;
            GetActiveObject(ref original, IntPtr.Zero, out factory);
            try {
                uint cookie;
                CoRegisterClassObject(ref alias, factory, 4, 1, out cookie);
                return cookie;
            } finally { Marshal.Release(factory); }
        }

        [DllImport("kernel32.dll", SetLastError=true, CharSet=CharSet.Unicode)]
        static extern SafeFileHandle CreateFile(string path, uint access, uint share, IntPtr security,
                                              uint disposition, uint flags, IntPtr template);
        [DllImport("kernel32.dll", SetLastError=true)]
        static extern bool DeviceIoControl(SafeFileHandle file, uint code, IntPtr input, uint inputSize,
                                          IntPtr output, uint outputSize, out uint returned, IntPtr overlapped);
        [DllImport("kernel32.dll", SetLastError=true)]
        static extern bool GetOverlappedResult(SafeFileHandle file, IntPtr overlapped, out uint bytes, bool wait);
        [DllImport("kernel32.dll", SetLastError=true)]
        static extern bool CancelIoEx(SafeFileHandle file, IntPtr overlapped);

        // Hold the level-one oplock break until the competing reads have all started.
        public sealed class ReadDelay : IDisposable {
            SafeFileHandle file;
            IntPtr ov;
            public ReadDelay(string path) {
                file = CreateFile(path, 0x80000000, 7, IntPtr.Zero, 3, 0x40000000, IntPtr.Zero);
                if (file.IsInvalid) throw new Win32Exception();
                ov = Marshal.AllocHGlobal(32);
                Marshal.Copy(new byte[32], 0, ov, 32);
                uint bytes;
                if (DeviceIoControl(file, 0x90000, IntPtr.Zero, 0, IntPtr.Zero, 0, out bytes, ov)
                    || Marshal.GetLastWin32Error() != 997) {
                    var error = new Win32Exception();
                    Dispose();
                    throw error;
                }
            }
            public bool Broken() {
                uint bytes;
                return GetOverlappedResult(file, ov, out bytes, false);
            }
            public void Dispose() {
                if (ov == IntPtr.Zero) return;
                uint bytes;
                CancelIoEx(file, ov);
                GetOverlappedResult(file, ov, out bytes, true);
                file.Dispose();
                Marshal.FreeHGlobal(ov);
                ov = IntPtr.Zero;
            }
        }
    }
}
'@
        }
        $script:app = Start-Terminal -Package Dev -Settings @{
            startupActions = ''; firstWindowPreference = 'defaultProfile'
            windowingBehavior = 'useNew'; 'warning.confirmOnClose' = 'never'
        }
        $script:pane = Get-ActivePane -App $script:app

        function Start-IsolatedCli($Clsid, [string[]]$Arguments) {
            $info = [Diagnostics.ProcessStartInfo]::new($script:app.WtcliPath)
            $info.UseShellExecute = $false
            $info.RedirectStandardInput = $true
            $info.RedirectStandardOutput = $true
            $info.RedirectStandardError = $true
            $info.Environment['WT_COM_CLSID'] = $Clsid
            $info.ArgumentList.Add('--json')
            foreach ($arg in $Arguments) { $info.ArgumentList.Add($arg) }
            $p = [Diagnostics.Process]::Start($info)
            $p.StandardInput.Close()
            @{ Process = $p; Output = $p.StandardOutput.ReadToEndAsync(); Error = $p.StandardError.ReadToEndAsync() }
        }

        function Stop-IsolatedCli($Client) {
            if (!$Client.Process.HasExited) { $Client.Process.Kill() }
            $Client.Process.Dispose()
        }
    }

    AfterAll {
        if ($script:app) { Stop-Terminal -App $script:app }
    }

    It 'serves both workers when only the COM class factory is published' {
        $alias = [guid]::NewGuid()
        $cookie = [ItE2E.WorkerIsolation]::Register([guid]$script:app.ComClsid, $alias)
        try {
            $client = Start-IsolatedCli $alias.ToString('B') @('get-settings', '--custom-acp-commands')
            try {
                $client.Process.WaitForExit(5000) | Should -BeTrue
                $client.Process.ExitCode | Should -Be 0
                $expected = $client.Output.Result | ConvertFrom-Json
            } finally { Stop-IsolatedCli $client }
            foreach ($kind in 'catalog','ownership') {
                $info = [Diagnostics.ProcessStartInfo]::new($script:app.WtcliPath)
                $info.UseShellExecute = $false
                $info.RedirectStandardInput = $true
                $info.RedirectStandardOutput = $true
                $info.Environment['WT_COM_CLSID'] = $alias.ToString('B')
                # Only the temporary class registered above is runtime-only.
                $info.Environment['WT_COM_RUNTIME_CLSID'] = $alias.ToString('B')
                $info.Arguments = "--json read-worker --kind $kind --parent-pid $PID"
                $worker = [Diagnostics.Process]::Start($info)
                try {
                    $worker.StandardInput.WriteLine('1')
                    $line = $worker.StandardOutput.ReadLineAsync()
                    $line.Wait(5000) | Should -BeTrue
                    $frame = $line.Result | ConvertFrom-Json
                    $frame.PSObject.Properties.Name | Should -Contain 'result'
                    if ($kind -eq 'catalog') {
                        if (($frame.result | ConvertTo-Json -Compress) -cne ($expected | ConvertTo-Json -Compress)) {
                            throw 'Catalog differs from the ordinary CLI projection'
                        }
                    } else {
                        ($frame.result | Where-Object session_id -eq $script:pane.session_id).window_id |
                            Should -Be $script:pane.window_id
                    }
                } finally {
                    $worker.StandardInput.Close()
                    if (!$worker.WaitForExit(3000)) { $worker.Kill() }
                    $worker.Dispose()
                }
            }
        } finally { [ItE2E.WorkerIsolation]::CoRevokeClassObject($cookie) }
    }

    It 'does not reject ordinary settings callers when reads overlap' {
        $clients = @()
        try {
            $delay = [ItE2E.WorkerIsolation+ReadDelay]::new($script:app.SettingsPath)
            try {
                foreach ($i in 1..10) {
                    $clients += Start-IsolatedCli $script:app.ComClsid @('get-settings')
                }
                Start-Sleep -Milliseconds 1200
                $delay.Broken() | Should -BeTrue
            } finally { $delay.Dispose() }
            foreach ($client in $clients) {
                $client.Process.WaitForExit(6000) | Should -BeTrue
                $client.Error.Result -match '0x800700AA' | Should -BeFalse
                $client.Process.ExitCode | Should -Be 0
            }
        } finally { foreach ($client in $clients) { Stop-IsolatedCli $client } }
    }
}
