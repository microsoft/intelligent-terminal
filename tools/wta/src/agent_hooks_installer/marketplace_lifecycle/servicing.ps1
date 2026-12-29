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
            return $event.WaitOne(0)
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

function OtherHost {
    return [Diagnostics.Process]::GetProcessesByName('WindowsTerminal').Length -ne 0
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
        (Digest $plan.terminal_settings) -ceq $plan.terminal_fingerprint -and
        (Digest $settings) -ceq $plan.config -and (Digest $legacy) -ceq $plan.legacy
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
