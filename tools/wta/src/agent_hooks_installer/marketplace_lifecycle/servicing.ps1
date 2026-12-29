# Copyright (c) Microsoft Corporation.
# Licensed under the MIT license.

# Embedded program, invoked only with the typed WTA allow record. Never
# import a script or evaluate command text from the record or the profile.
$ErrorActionPreference = 'Stop'
$plan = ConvertFrom-Json -InputObject $env:WTA_SERVICING_DATA
$env:WTA_SERVICING_PROGRAM = $null
$env:WTA_SERVICING_DATA = $null
$policyKey = 'Software\Policies\Microsoft\IntelligentTerminal'
$settings = [IO.Path]::Combine($plan.profile, 'settings.json')
$legacy = [IO.Path]::Combine($plan.profile, 'config.json')

function WaitForServicing($parent, $event) {
    # Pin the original process handle before checking its creation time.
    # WaitForExit then observes this generation, not a reused PID.
    $null = $parent.Handle
    if ($parent.StartTime.ToFileTimeUtc().ToString() -cne $plan.start) { return $false }
    while (-not $event.WaitOne(0)) {
        if ($parent.WaitForExit(200)) {
            # A confirmed close wins if the event and exit were both
            # delivered during the same wait. Death alone never authorizes.
            if ($event.WaitOne(0)) { return $true }
            # This exact host exited without signaling. The continuation
            # cannot mutate anything or publish a result after this point.
            [IO.File]::WriteAllText([IO.Path]::ChangeExtension($plan.result, 'unsignaled'), 'unsignaled')
            return $false
        }
    }
    return $true
}

function UnconfiguredPolicy {
    foreach ($hive in [Microsoft.Win32.Registry]::LocalMachine, [Microsoft.Win32.Registry]::CurrentUser) {
        $key = $hive.OpenSubKey($policyKey)
        if ($null -eq $key) { continue }
        try {
            foreach ($name in 'AllowAgentSessionHooks','AllowedAgents','AllowAutomaticApproval') {
                if ($key.GetValueNames() -contains $name) { return $false }
            }
        } finally { $key.Dispose() }
    }
    return $true
}

function Missing([string] $path) {
    try { $null = [IO.File]::GetAttributes($path); return $false }
    catch [IO.FileNotFoundException], [IO.DirectoryNotFoundException] { return $true }
}

function Digest([string] $path) {
    if (Missing $path) { return $null }
    $file = [IO.File]::OpenRead($path)
    $sha = [Security.Cryptography.SHA256]::Create()
    try {
        if ($file.Length -gt 4194304) { throw 'profile too large' }
        return [BitConverter]::ToString($sha.ComputeHash($file)).Replace('-', '')
    } finally {
        $sha.Dispose()
        $file.Dispose()
    }
}

function HostApi {
    if ($null -ne $script:hostApi) { return $script:hostApi }
    # Use the same Windows APIs as the native scan, but keep the servicing
    # continuation independent of the removed package and of compiler files.
    $assembly = [AppDomain]::CurrentDomain.DefineDynamicAssembly(
        [Reflection.AssemblyName]::new('WtaServicingHostScan'), [Reflection.Emit.AssemblyBuilderAccess]::Run)
    $type = $assembly.DefineDynamicModule('Native').DefineType('HostScan')
    $ptrRef = [IntPtr].MakeByRefType()
    $countRef = [uint32].MakeByRefType()
    foreach ($entry in @(
        @{ name = 'WTSEnumerateProcessesW'; dll = 'wtsapi32.dll'; result = [int]; args = [type[]]@([IntPtr], [uint32], [uint32], $ptrRef, $countRef) }
        @{ name = 'WTSFreeMemory'; dll = 'wtsapi32.dll'; result = [void]; args = [type[]]@([IntPtr]) }
        @{ name = 'OpenProcess'; dll = 'kernel32.dll'; result = [IntPtr]; args = [type[]]@([uint32], [int], [uint32]) }
        @{ name = 'WaitForSingleObject'; dll = 'kernel32.dll'; result = [uint32]; args = [type[]]@([IntPtr], [uint32]) }
        @{ name = 'GetPackageFamilyName'; dll = 'kernel32.dll'; result = [int]; args = [type[]]@([IntPtr], $countRef, [Text.StringBuilder]) }
        @{ name = 'CloseHandle'; dll = 'kernel32.dll'; result = [int]; args = [type[]]@([IntPtr]) }
    )) {
        $method = $type.DefinePInvokeMethod($entry.name, $entry.dll, 'Public, Static, PinvokeImpl',
            'Standard', $entry.result, $entry.args, 'Winapi', 'Unicode')
        $method.SetImplementationFlags($method.GetMethodImplementationFlags() -bor 'PreserveSig')
    }
    $script:hostApi = $type.CreateType()
    return $script:hostApi
}

function TerminalProcesses {
    $api = HostApi
    $rows = [IntPtr]::Zero
    $count = [uint32]0
    if ($api::WTSEnumerateProcessesW([IntPtr]::Zero, 0, 1, [ref]$rows, [ref]$count) -eq 0 -or
        $rows -eq [IntPtr]::Zero) { throw 'could not enumerate hosts' }
    try {
        # WTS_PROCESS_INFOW: session id, process id, process name, user SID.
        $stride = 8 + 2 * [IntPtr]::Size
        for ($i = 0; $i -lt $count; $i++) {
            $row = [IntPtr]::Add($rows, $i * $stride)
            $name = [Runtime.InteropServices.Marshal]::ReadIntPtr($row, 8)
            if ([Runtime.InteropServices.Marshal]::PtrToStringUni($name) -ine 'WindowsTerminal.exe') { continue }
            $sid = [Runtime.InteropServices.Marshal]::ReadIntPtr($row, 8 + [IntPtr]::Size)
            $user = $null
            if ($sid -ne [IntPtr]::Zero) {
                try { $user = [Security.Principal.SecurityIdentifier]::new($sid).Value }
                catch [ArgumentException] {} # Unknown identity cannot rule out the host.
            }
            [pscustomobject]@{ Id = [Runtime.InteropServices.Marshal]::ReadInt32($row, 4); User = $user }
        }
    } finally { $api::WTSFreeMemory($rows) }
}

function HostFamily([uint32] $processId) {
    $api = HostApi
    # SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION
    $handle = $api::OpenProcess(0x101000, 0, $processId)
    if ($handle -eq [IntPtr]::Zero) { throw 'could not inspect potential host' }
    try {
        $status = $api::WaitForSingleObject($handle, 0)
        if ($status -eq 0) { return } # This process already exited.
        if ($status -ne 258) { throw 'could not check potential host' }
        $size = [uint32]256
        $family = [Text.StringBuilder]::new([int]$size)
        $status = $api::GetPackageFamilyName($handle, [ref]$size, $family)
        if ($status -eq 15700) { return } # APPMODEL_ERROR_NO_PACKAGE
        if ($status -ne 0 -or $family.Length -eq 0) { throw 'could not identify potential host package' }
        return $family.ToString()
    } finally { $null = $api::CloseHandle($handle) }
}

function OtherHost {
    $identity = [Security.Principal.WindowsIdentity]::GetCurrent()
    try { $user = $identity.User.Value }
    finally { $identity.Dispose() }
    if (-not $user -or -not $plan.host_families) { return $true }
    foreach ($hostProcess in (TerminalProcesses)) {
        if ($hostProcess.User -and $hostProcess.User -cne $user) { continue }
        if ($plan.host_families -icontains (HostFamily $hostProcess.Id)) { return $true }
    }
    return $false
}

function Copilot([string] $arguments) {
    $remaining = 12000 - $budget.ElapsedMilliseconds
    if ($remaining -le 0) { throw 'servicing deadline elapsed' }
    $start = New-Object Diagnostics.ProcessStartInfo
    $start.FileName = $plan.executable
    $start.Arguments = '--no-auto-update --no-auto-login --disable-client-telemetry ' + $arguments
    $start.WorkingDirectory = $plan.profile
    $start.UseShellExecute = $false
    $start.CreateNoWindow = $true
    $start.RedirectStandardInput = $true
    $start.RedirectStandardOutput = $true
    $process = [Diagnostics.Process]::Start($start)
    try {
        $process.StandardInput.Close()
        $output = $process.StandardOutput.ReadToEndAsync()
        if (-not $process.WaitForExit([int][Math]::Min(2500, $remaining))) {
            $process.Kill()
            throw 'Copilot timeout'
        }
        if ($process.ExitCode -ne 0) { throw 'Copilot command failed' }
        $remaining = 12000 - $budget.ElapsedMilliseconds
        if ($remaining -le 0 -or -not $output.Wait([int][Math]::Min(500, $remaining)) -or $output.Result.Length -gt 4194304) {
            throw 'Copilot output was not confirmed'
        }
        return $output.Result
    } finally { $process.Dispose() }
}

function CatalogRows {
    $json = Copilot 'plugin marketplace list --json'
    if (-not $json.Trim().StartsWith('[')) { throw 'invalid listing' }
    return (ConvertFrom-Json -InputObject $json) | Where-Object { $_.name -ieq 'wt-local' }
}

function Unchanged {
    $file = New-Object IO.FileInfo($plan.executable)
    if (-not $file.Exists -or $file.Length.ToString() -cne $plan.executable_length -or
        $file.LastWriteTimeUtc.ToFileTimeUtc().ToString() -cne $plan.executable_modified) { return $false }
    return (UnconfiguredPolicy) -and -not (OtherHost) -and (Missing $plan.source) -and
        $budget.ElapsedMilliseconds -lt 12000 -and
        [DateTimeOffset]::UtcNow.ToUnixTimeSeconds() -le $plan.expires -and
        (Digest $settings) -ceq $plan.config -and (Digest $legacy) -ceq $plan.legacy -and
        (Digest $plan.terminal_settings) -ceq $plan.terminal_fingerprint
}

function Authorized {
    $file = New-Object IO.FileInfo($plan.ledger)
    if (-not $file.Exists -or $file.Length -gt 4194304) { return $false }
    $state = ConvertFrom-Json -InputObject ([IO.File]::ReadAllText($plan.ledger))
    $entry = $state.servicing.PSObject.Properties[$plan.attempt].Value
    return $null -ne $entry -and $entry.profile -ceq $plan.profile -and $entry.source -ceq $plan.source -and
        $null -eq $state.pending.PSObject.Properties[$plan.receipt_key]
}

try {
    $parent = [Diagnostics.Process]::GetProcessById($plan.parent)
    try {
        $event = [Threading.EventWaitHandle]::OpenExisting($plan.event, [Security.AccessControl.EventWaitHandleRights]::Synchronize)
        try {
            if (-not (WaitForServicing $parent $event)) { exit 1 }
        } finally { $event.Dispose() }
        $budget = [Diagnostics.Stopwatch]::StartNew()
        while ($budget.ElapsedMilliseconds -lt 12000) {
            if ($parent.HasExited -and (Missing $plan.source)) { break }
            [Threading.Thread]::Sleep(50)
        }
        if (-not $parent.HasExited -or -not (Unchanged)) { exit 1 }
    } finally { $parent.Dispose() }
    $mutex = New-Object Threading.Mutex($false, 'Local\Microsoft.WindowsTerminal.Wta.HookMutation')
    try {
        if (-not $mutex.WaitOne(0)) { exit 1 }
        try {
            $lease = [IO.File]::Open($plan.lock, 'OpenOrCreate', 'Write', 'None')
            try {
                if (-not (Authorized) -or -not (Unchanged)) { exit 1 }
                $env:COPILOT_HOME = $plan.profile
                $rows = @(CatalogRows)
                if ($rows.Count -ne 1 -or $rows[0].name -cne 'wt-local' -or
                    $rows[0].managed -eq $true -or $rows[0].isDefault -eq $true) { exit 1 }
                $observed = $rows[0].path
                if (-not $observed -and $rows[0].source -is [string] -and $rows[0].source.StartsWith('Local: ')) {
                    $observed = $rows[0].source.Substring(7)
                } elseif (-not $observed) { $observed = $rows[0].source.path }
                if ($observed -ine $plan.source -or -not (Authorized) -or -not (Unchanged)) { exit 1 }
                # The shared lease excludes WTA, not direct provider writes.
                # Copilot offers no atomic expected-source/inventory removal.
                $null = Copilot 'plugin marketplace remove wt-local --force'
                $after = Digest $settings
                if (-not $after -or $after -ceq $plan.config -or @(CatalogRows).Count -ne 0 -or
                    (Digest $legacy) -cne $plan.legacy -or (Digest $settings) -cne $after) { exit 1 }
                # Evidence of an observed outcome, not a restore receipt.
                # Startup checks the exact expected semantic state and native
                # plugin inventory before adopting this observation.
                $temp = $plan.result + '.tmp'
                [IO.File]::WriteAllText($temp, $after)
                [IO.File]::Move($temp, $plan.result)
            } finally { $lease.Dispose() }
        } finally { $mutex.ReleaseMutex() }
    } finally { $mutex.Dispose() }
} catch { exit 1 }
