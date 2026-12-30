# Shell Integration — non-invasive prompt wrapper
# Emits OSC 133 (command marks / exit code), OSC 9;9 (CWD), OSC 9001
# (shell identity / resume), and root-scoped OSC 7501 (program status)
# in local Intelligent Terminal panes, and emits ONLY root-scoped OSC 7501
# plus OSC 133;A / 133;B prompt boundaries in interactive SSH sessions.
#
# Compatible with Windows PowerShell 5.1+ and PowerShell 7+.
# Safe to source multiple times (idempotent guard).

$__osc7501IsLocal = ($env:INTELLIGENT_TERMINAL -eq '1')
$__osc7501HasSsh = (-not [string]::IsNullOrEmpty($env:SSH_CONNECTION)) -or
    (-not [string]::IsNullOrEmpty($env:SSH_CLIENT)) -or
    (-not [string]::IsNullOrEmpty($env:SSH_TTY))
$__osc7501ForceInteractive = ($env:OSC7501_SHELL_INTEGRATION_TEST -eq '1')
$__osc7501FullLanguage = ($ExecutionContext.SessionState.LanguageMode -eq 'FullLanguage')
$__osc7501ConsoleUnredirected = try {
    (-not [Console]::IsInputRedirected) -and (-not [Console]::IsOutputRedirected)
}
catch {
    $false
}
$__osc7501InteractiveConsole = $__osc7501ForceInteractive -or (
    $Host.Name -eq 'ConsoleHost' -and
    $__osc7501FullLanguage -and
    $__osc7501ConsoleUnredirected
)
$__osc7501IsSsh = (-not $__osc7501IsLocal) -and $__osc7501HasSsh -and $__osc7501InteractiveConsole

if ((-not $__osc7501IsLocal) -and (-not $__osc7501IsSsh)) {
    Remove-Variable -Name '__osc7501*' -ErrorAction Ignore
    return
}

if (-not [bool](Get-Variable -Name '__ShellInteg_Osc7501Installed' -Scope Global -ValueOnly -ErrorAction Ignore)) {
    try {

    $__osc7501AlreadyInstalled = [bool](Get-Variable -Name '__ShellInteg_Installed' -Scope Global -ValueOnly -ErrorAction Ignore)
    $__osc7501ExistingOriginalPrompt = Get-Variable -Name '__ShellInteg_OriginalPrompt' -Scope Global -ValueOnly -ErrorAction Ignore
    $__osc7501ExistingOriginalReadLine = Get-Variable -Name '__ShellInteg_OriginalPSConsoleHostReadLine' -Scope Global -ValueOnly -ErrorAction Ignore
    $__osc7501ExistingWrapper = Get-Variable -Name '__ShellInteg_Wrapper' -Scope Global -ValueOnly -ErrorAction Ignore
    $__osc7501ExistingWrappers = Get-Variable -Name '__ShellInteg_Wrappers' -Scope Global -ValueOnly -ErrorAction Ignore

    # ── Escape characters (PS 5.1 doesn't support `e / `a literals) ──
    $Global:__ShellInteg_ESC = [char]0x1B   # ESC
    $Global:__ShellInteg_BEL = [char]0x07   # BEL (OSC string terminator)

    # ── Snapshot the user's current prompt before we touch it ──────────
    # Unwrap only recognized v15 prompt/ReadLine wrappers so custom prompts
    # (e.g. Oh My Posh) or ReadLine hooks installed after v15 are preserved.
    $__osc7501CurrentPrompt = $function:global:prompt
    $__osc7501IsKnownPromptWrapper = ($null -ne $__osc7501ExistingWrapper -and $__osc7501CurrentPrompt -eq $__osc7501ExistingWrapper)
    if (-not $__osc7501IsKnownPromptWrapper -and $__osc7501FullLanguage -and $null -ne $__osc7501ExistingWrappers -and $null -ne $__osc7501CurrentPrompt) {
        $__osc7501KnownMarker = $null
        if ($__osc7501ExistingWrappers.TryGetValue($__osc7501CurrentPrompt, [ref]$__osc7501KnownMarker)) {
            $__osc7501IsKnownPromptWrapper = $true
        }
    }
    if ($__osc7501AlreadyInstalled -and $__osc7501IsKnownPromptWrapper) {
        $__osc7501ClosurePrompt = if ($__osc7501FullLanguage -and $null -ne $__osc7501CurrentPrompt.Module) {
            & $__osc7501CurrentPrompt.Module { Get-Variable -Name '__ShellInteg_OriginalPrompt' -ValueOnly -ErrorAction Ignore }
        }
        else {
            $null
        }
        if ($__osc7501ClosurePrompt -is [scriptblock]) {
            $Global:__ShellInteg_OriginalPrompt = $__osc7501ClosurePrompt
        }
        elseif ($__osc7501ExistingOriginalPrompt -is [scriptblock]) {
            $Global:__ShellInteg_OriginalPrompt = $__osc7501ExistingOriginalPrompt
        }
        else {
            $Global:__ShellInteg_OriginalPrompt = $__osc7501CurrentPrompt
        }
    }
    else {
        $Global:__ShellInteg_OriginalPrompt = $__osc7501CurrentPrompt
    }

    $__osc7501V15ReadLineBody = '__ShellInteg_Rearm $line = & $Global:__ShellInteg_OriginalPSConsoleHostReadLine @args $Global:__ShellInteg_LastSubmittedLine = if ($line -is [string]) { $line } else { $null } if ($line -is [string]) { $resume = __ShellInteg_GetResumeTarget $line if ($null -ne $resume) { $resumeMark = ''{0}]9001;Resume;{1};{2}{3}'' -f $Global:__ShellInteg_ESC, $resume.Agent, $resume.SessionId, $Global:__ShellInteg_BEL [Console]::Write($resumeMark) } } return $line'
    $__osc7501ReadLineItem = if ($__osc7501FullLanguage) {
        $ExecutionContext.SessionState.InvokeCommand.GetCommand(
            'global:PSConsoleHostReadLine',
            [System.Management.Automation.CommandTypes]::Function)
    }
    else {
        Get-Item -LiteralPath Function:\PSConsoleHostReadLine -ErrorAction Ignore
    }
    if ($__osc7501AlreadyInstalled -and
        $null -ne $__osc7501ExistingOriginalReadLine -and
        $null -ne $__osc7501ReadLineItem -and
        ($__osc7501ReadLineItem.Options -notmatch 'ReadOnly|Constant') -and
        ((($function:global:PSConsoleHostReadLine.ToString() -replace '\s+', ' ').Trim()) -ceq $__osc7501V15ReadLineBody)) {
        try {
            Set-Item Function:\global:PSConsoleHostReadLine $__osc7501ExistingOriginalReadLine -ErrorAction Stop
        }
        catch {
            # Leave ReadLine untouched if it cannot be replaced.
        }
    }

    $Global:__ShellInteg_LastHistoryId = -1
    $Global:__ShellInteg_LastErrorRecord = if ($Global:Error.Count -gt 0) { $Global:Error[0] } else { $null }
    $Global:__ShellInteg_LastSubmittedLine = $null
    $Global:__ShellInteg_StatusPending = $false
    $Global:__ShellInteg_StatusLabel = $null
    $Global:__ShellInteg_StatusStopwatch = $null
    $Global:__ShellInteg_Wrappers = $null
    $Global:__ShellInteg_PrevPrompt = $null
    $Global:__ShellInteg_Rendering = $false
    $Global:__ShellInteg_ReadLineWrapped = $false
    $Global:__ShellInteg_ReadLineWrapper = $null
    $Global:__ShellInteg_ReadLineWrappers = if ($__osc7501FullLanguage) {
        New-Object 'System.Runtime.CompilerServices.ConditionalWeakTable[System.Management.Automation.ScriptBlock,System.Object]'
    }
    else {
        $null
    }
    $Global:__ShellInteg_ReadingLine = $false
    $Global:__ShellInteg_LookupHook = $null
    $Global:__ShellInteg_PrevLookupAction = $null
    $Global:__ShellInteg_InLookupHook = $false
    $Global:__ShellInteg_CanInspectErrors = $__osc7501FullLanguage
    $Global:__ShellInteg_SshOnly = $__osc7501IsSsh
    $Global:__ShellInteg_Installed = $true
    $Global:__ShellInteg_Osc7501Installed = $true

    function Global:__ShellInteg_EncodeStatusMessage {
        param([string]$Text)
        if ([string]::IsNullOrWhiteSpace($Text)) { return '' }
        # Strip unpaired UTF-16 surrogates and C0/C1 controls so Base64 decodes
        # to valid, control-free UTF-8 as required by ProgramStatus.cpp.
        $sanitized = $Text -replace '[\uD800-\uDBFF](?![\uDC00-\uDFFF])|(?<![\uD800-\uDBFF])[\uDC00-\uDFFF]', ''
        $clean = ($sanitized -replace '[\x00-\x1F\x7F-\x9F]+', ' ').Trim()
        if ($clean.Length -gt 64) {
            $limit = if ([char]::IsHighSurrogate($clean[63])) { 63 } else { 64 }
            $clean = $clean.Substring(0, $limit).TrimEnd()
        }
        if ([string]::IsNullOrEmpty($clean)) { return '' }
        return [Convert]::ToBase64String([System.Text.Encoding]::UTF8.GetBytes($clean))
    }

    function Global:__ShellInteg_GetMinimumDoneSeconds {
        $configured = Get-Variable -Name 'Osc7501MinDoneSeconds' -Scope Global -ValueOnly -ErrorAction Ignore
        if ($null -ne $configured) {
            $parsed = 0.0
            if ($configured -is [double] -or $configured -is [int] -or $configured -is [decimal] -or $configured -is [single]) {
                $parsed = [double]$configured
                if (-not [double]::IsNaN($parsed) -and -not [double]::IsInfinity($parsed) -and $parsed -ge 0.0) {
                    return $parsed
                }
            }
            elseif ([double]::TryParse(
                [string]$configured,
                [System.Globalization.NumberStyles]::Float,
                [System.Globalization.CultureInfo]::InvariantCulture,
                [ref]$parsed) -and -not [double]::IsNaN($parsed) -and -not [double]::IsInfinity($parsed) -and $parsed -ge 0.0) {
                return $parsed
            }
        }
        if (-not [string]::IsNullOrWhiteSpace($env:OSC7501_MIN_DONE_SECONDS)) {
            $parsed = 0.0
            if ([double]::TryParse(
                $env:OSC7501_MIN_DONE_SECONDS,
                [System.Globalization.NumberStyles]::Float,
                [System.Globalization.CultureInfo]::InvariantCulture,
                [ref]$parsed) -and -not [double]::IsNaN($parsed) -and -not [double]::IsInfinity($parsed) -and $parsed -ge 0.0) {
                return $parsed
            }
        }
        return 2.0
    }

    function Global:__ShellInteg_IsOptionPrefix {
        param([string]$Argument, [string]$FullOption, [int]$MinimumLength)
        if ([string]::IsNullOrEmpty($Argument) -or
            $Argument.Length -lt $MinimumLength -or
            $Argument.Length -gt $FullOption.Length) {
            return $false
        }
        return $FullOption.StartsWith($Argument, [StringComparison]::OrdinalIgnoreCase)
    }

    function Global:__ShellInteg_GetCommandLeafName {
        param([string]$CommandName)
        if ([string]::IsNullOrWhiteSpace($CommandName)) { return '' }
        $idx = $CommandName.LastIndexOfAny([char[]]@([char]'/', [char]'\'))
        $leaf = if ($idx -ge 0) { $CommandName.Substring($idx + 1) } else { $CommandName }
        return ($leaf -replace '\.(?:exe|cmd|bat|ps1)$', '')
    }

    function Global:__ShellInteg_GetGlobalFunction {
        param([string]$Name)
        if ($Global:__ShellInteg_CanInspectErrors) {
            return $ExecutionContext.SessionState.InvokeCommand.GetCommand(
                "global:$Name",
                [System.Management.Automation.CommandTypes]::Function)
        }
        return (Get-Item -LiteralPath "Function:\$Name" -ErrorAction Ignore)
    }

    function Global:__ShellInteg_NormalizePowerShellOption {
        param([string]$Argument, [switch]$AllowDoubleDash)
        if ([string]::IsNullOrEmpty($Argument)) {
            return @{ Option = $Argument; HasInlineValue = $false }
        }
        if ($Argument -eq '-?' -or $Argument -eq '/?' -or ($AllowDoubleDash -and $Argument -eq '--?')) {
            return @{ Option = '-?'; HasInlineValue = $false }
        }
        $startsDoubleDash = ($AllowDoubleDash -and $Argument.StartsWith('--', [StringComparison]::Ordinal))
        $startsSlash = $Argument.StartsWith('/', [StringComparison]::Ordinal)
        $startsDash = $Argument.StartsWith('-', [StringComparison]::Ordinal)
        $colonIdx = $Argument.IndexOf(':')
        $hasInline = $false
        $rawSwitch = $null
        if ($startsDoubleDash -and $Argument -match '^--([A-Za-z]+)$') {
            $rawSwitch = $Matches[1]
        }
        elseif (($startsSlash -and $Argument.IndexOf('/', 1) -lt 0 -and $Argument -notmatch '(?i)\.ps1$') -or
            ($startsDash -and -not $Argument.StartsWith('--', [StringComparison]::Ordinal) -and $colonIdx -gt 1)) {
            $hasInline = ($colonIdx -gt 1)
            $rawSwitch = if ($hasInline) {
                $Argument.Substring(1, $colonIdx - 1)
            }
            else {
                $Argument.Substring(1)
            }
        }
        if ($null -ne $rawSwitch -and $rawSwitch -match '^[A-Za-z]+$') {
            $candidate = '-' + $rawSwitch
            $isRecognized = (
                $candidate -match '^(?i)-(?:c|cwa|e|ec|ea|ep|ex|if|o|of|wd|s|sshs|i|l|sta|mta)$' -or
                (__ShellInteg_IsOptionPrefix $candidate '-Help' 2) -or
                (__ShellInteg_IsOptionPrefix $candidate '-Version' 2) -or
                (__ShellInteg_IsOptionPrefix $candidate '-NoExit' 4) -or
                (__ShellInteg_IsOptionPrefix $candidate '-NonInteractive' 5) -or
                (__ShellInteg_IsOptionPrefix $candidate '-NoLogo' 4) -or
                (__ShellInteg_IsOptionPrefix $candidate '-NoProfile' 4) -or
                (__ShellInteg_IsOptionPrefix $candidate '-NoProfileLoadTime' 10) -or
                (__ShellInteg_IsOptionPrefix $candidate '-Interactive' 2) -or
                (__ShellInteg_IsOptionPrefix $candidate '-Login' 2) -or
                (__ShellInteg_IsOptionPrefix $candidate '-SSHServerMode' 5) -or
                (__ShellInteg_IsOptionPrefix $candidate '-EncodedCommand' 3) -or
                (__ShellInteg_IsOptionPrefix $candidate '-EncodedArguments' 9) -or
                (__ShellInteg_IsOptionPrefix $candidate '-ExecutionPolicy' 3) -or
                (__ShellInteg_IsOptionPrefix $candidate '-ConfigurationName' 7) -or
                (__ShellInteg_IsOptionPrefix $candidate '-ConfigurationFile' 15) -or
                (__ShellInteg_IsOptionPrefix $candidate '-CustomPipeName' 3) -or
                (__ShellInteg_IsOptionPrefix $candidate '-SettingsFile' 3) -or
                (__ShellInteg_IsOptionPrefix $candidate '-InputFormat' 4) -or
                (__ShellInteg_IsOptionPrefix $candidate '-OutputFormat' 2) -or
                (__ShellInteg_IsOptionPrefix $candidate '-WindowStyle' 2) -or
                (__ShellInteg_IsOptionPrefix $candidate '-WorkingDirectory' 3) -or
                (__ShellInteg_IsOptionPrefix $candidate '-PSConsoleFile' 4) -or
                (__ShellInteg_IsOptionPrefix $candidate '-File' 2) -or
                (__ShellInteg_IsOptionPrefix $candidate '-Command' 3) -or
                (__ShellInteg_IsOptionPrefix $candidate '-CommandWithArgs' 9)
            )
            if ($isRecognized) {
                return @{ Option = $candidate; HasInlineValue = $hasInline }
            }
        }
        return @{ Option = $Argument; HasInlineValue = $false }
    }

    function Global:__ShellInteg_SplitEnvString {
        param([string]$Text)
        if ([string]::IsNullOrWhiteSpace($Text)) { return @() }
        $tokens = New-Object 'System.Collections.Generic.List[string]'
        $current = New-Object System.Text.StringBuilder
        $hasToken = $false
        $inSingle = $false
        $inDouble = $false
        $len = $Text.Length
        for ($idx = 0; $idx -lt $len; $idx++) {
            $ch = $Text[$idx]
            if ($inSingle) {
                if ($ch -eq [char]"'") {
                    $inSingle = $false
                }
                elseif ($ch -eq [char]'\' -and ($idx + 1) -lt $len -and $Text[$idx + 1] -in @([char]"'", [char]'\')) {
                    [void]$current.Append($Text[$idx + 1])
                    $idx++
                }
                else {
                    [void]$current.Append($ch)
                }
                continue
            }
            if ($inDouble) {
                if ($ch -eq [char]'"') {
                    $inDouble = $false
                }
                elseif ($ch -eq [char]'\' -and ($idx + 1) -lt $len) {
                    $next = $Text[$idx + 1]
                    if ($next -eq [char]'_') {
                        [void]$current.Append([char]' ')
                        $idx++
                    }
                    elseif ($next -eq [char]'c') {
                        $idx = $len
                        break
                    }
                    elseif ($next -eq [char]'f') {
                        [void]$current.Append([char]0x0C)
                        $idx++
                    }
                    elseif ($next -eq [char]'n') {
                        [void]$current.Append([char]"`n")
                        $idx++
                    }
                    elseif ($next -eq [char]'r') {
                        [void]$current.Append([char]"`r")
                        $idx++
                    }
                    elseif ($next -eq [char]'t') {
                        [void]$current.Append([char]"`t")
                        $idx++
                    }
                    elseif ($next -eq [char]'v') {
                        [void]$current.Append([char]0x0B)
                        $idx++
                    }
                    elseif ($next -in @([char]'"', [char]'\', [char]'$', [char]'`', [char]'#', [char]"'")) {
                        [void]$current.Append($next)
                        $idx++
                    }
                    elseif ($next -eq [char]"`n") {
                        $idx++
                    }
                    elseif ($next -eq [char]"`r" -and ($idx + 2) -lt $len -and $Text[$idx + 2] -eq [char]"`n") {
                        $idx += 2
                    }
                    else {
                        [void]$current.Append($ch)
                    }
                }
                else {
                    [void]$current.Append($ch)
                }
                continue
            }
            if ($ch -eq [char]'\' -and ($idx + 1) -lt $len) {
                $next = $Text[$idx + 1]
                if ($next -eq [char]'_') {
                    if ($hasToken) {
                        $tokens.Add($current.ToString())
                        [void]$current.Clear()
                        $hasToken = $false
                    }
                    $idx++
                    continue
                }
                if ($next -eq [char]'c') {
                    $idx = $len
                    break
                }
                if ($next -eq [char]'f') {
                    $hasToken = $true
                    [void]$current.Append([char]0x0C)
                    $idx++
                    continue
                }
                if ($next -eq [char]'n') {
                    $hasToken = $true
                    [void]$current.Append([char]"`n")
                    $idx++
                    continue
                }
                if ($next -eq [char]'r') {
                    $hasToken = $true
                    [void]$current.Append([char]"`r")
                    $idx++
                    continue
                }
                if ($next -eq [char]'t') {
                    $hasToken = $true
                    [void]$current.Append([char]"`t")
                    $idx++
                    continue
                }
                if ($next -eq [char]'v') {
                    $hasToken = $true
                    [void]$current.Append([char]0x0B)
                    $idx++
                    continue
                }
                if ($next -eq [char]"`n") {
                    $idx++
                    continue
                }
                if ($next -eq [char]"`r" -and ($idx + 2) -lt $len -and $Text[$idx + 2] -eq [char]"`n") {
                    $idx += 2
                    continue
                }
                $hasToken = $true
                [void]$current.Append($next)
                $idx++
                continue
            }
            if ($ch -eq [char]"'") {
                $inSingle = $true
                $hasToken = $true
                continue
            }
            if ($ch -eq [char]'"') {
                $inDouble = $true
                $hasToken = $true
                continue
            }
            if ($ch -eq [char]'#' -and -not $hasToken) {
                break
            }
            if ($ch -in @([char]' ', [char]"`t", [char]"`r", [char]"`n", [char]0x0B, [char]0x0C)) {
                if ($hasToken) {
                    $tokens.Add($current.ToString())
                    [void]$current.Clear()
                    $hasToken = $false
                }
                continue
            }
            $hasToken = $true
            [void]$current.Append($ch)
        }
        if ($hasToken) {
            $tokens.Add($current.ToString())
        }
        return [string[]]$tokens.ToArray()
    }

    function Global:__ShellInteg_IsSimpleInteractiveCommandString {
        param([string]$CommandString, [int]$Depth = 0)
        if ([string]::IsNullOrWhiteSpace($CommandString) -or $Depth -gt 4) { return $false }
        if ($CommandString -match '[;|&<>()$`\\\r\n#]') { return $false }
        $tokens = New-Object 'System.Collections.Generic.List[string]'
        $assignmentFlags = New-Object 'System.Collections.Generic.List[bool]'
        $current = New-Object System.Text.StringBuilder
        $hasToken = $false
        $prefixHadQuote = $false
        $sawUnquotedEquals = $false
        $isAssignment = $false
        $inSingle = $false
        $inDouble = $false
        for ($idx = 0; $idx -lt $CommandString.Length; $idx++) {
            $ch = $CommandString[$idx]
            if ($inSingle) {
                if ($ch -eq [char]"'") { $inSingle = $false }
                else { [void]$current.Append($ch) }
                continue
            }
            if ($inDouble) {
                if ($ch -eq [char]'"') { $inDouble = $false }
                else { [void]$current.Append($ch) }
                continue
            }
            if ($ch -eq [char]"'") {
                $inSingle = $true
                $hasToken = $true
                if (-not $sawUnquotedEquals) { $prefixHadQuote = $true }
                continue
            }
            if ($ch -eq [char]'"') {
                $inDouble = $true
                $hasToken = $true
                if (-not $sawUnquotedEquals) { $prefixHadQuote = $true }
                continue
            }
            if ($ch -eq [char]' ' -or $ch -eq [char]"`t") {
                if ($hasToken) {
                    $tokens.Add($current.ToString())
                    $assignmentFlags.Add($isAssignment)
                    [void]$current.Clear()
                    $hasToken = $false
                    $prefixHadQuote = $false
                    $sawUnquotedEquals = $false
                    $isAssignment = $false
                }
                continue
            }
            if ($ch -eq [char]'=' -and -not $sawUnquotedEquals) {
                $sawUnquotedEquals = $true
                if (-not $prefixHadQuote -and $current.ToString() -cmatch '^[A-Za-z_][A-Za-z0-9_]*$') {
                    $isAssignment = $true
                }
            }
            $hasToken = $true
            [void]$current.Append($ch)
        }
        if ($inSingle -or $inDouble) { return $false }
        if ($hasToken) {
            $tokens.Add($current.ToString())
            $assignmentFlags.Add($isAssignment)
        }
        $pos = 0
        while ($pos -lt $tokens.Count -and $assignmentFlags[$pos]) {
            $pos++
        }
        # Bash resolves `exec` and its options after quote removal (unlike reserved words).
        if ($pos -lt $tokens.Count -and $tokens[$pos] -ceq 'exec') {
            $pos++
            while ($pos -lt $tokens.Count) {
                if ($tokens[$pos] -ceq '--') { $pos++; break }
                if ($tokens[$pos] -ceq '-a') { $pos += 2; continue }
                if ($tokens[$pos] -cmatch '^-[cl]+$') { $pos++; continue }
                break
            }
        }
        if ($pos -ge $tokens.Count) { return $false }
        $cmdWord = $tokens[$pos]
        if ([string]::IsNullOrWhiteSpace($cmdWord)) { return $false }
        $cmdArgs = if (($pos + 1) -lt $tokens.Count) {
            $tailCount = $tokens.Count - ($pos + 1)
            $slice = New-Object string[] $tailCount
            $tokens.CopyTo($pos + 1, $slice, 0, $tailCount)
            $slice
        }
        else {
            @()
        }
        return (__ShellInteg_IsInteractiveInvocation -CommandName $cmdWord -Arguments $cmdArgs -Depth ($Depth + 1))
    }

    function Global:__ShellInteg_IsInteractiveInvocation {
        param([string]$CommandName, [string[]]$Arguments = @(), [int]$Depth = 0, [switch]$HasPipedInput)
        if ([string]::IsNullOrWhiteSpace($CommandName) -or $Depth -gt 4) { return $false }
        if ($null -eq $Arguments) { $Arguments = @() } else { $Arguments = @($Arguments) }
        $baseName = __ShellInteg_GetCommandLeafName $CommandName
        if ([string]::IsNullOrWhiteSpace($baseName)) { return $false }
        $lowerName = $baseName.ToLowerInvariant()

        $interactiveNames = @(
            'copilot', 'claude', 'gemini', 'codex', 'opencode', 'agy',
            'pi', 'crush', 'vim', 'nvim', 'nano', 'less', 'more', 'ssh',
            'tmux', 'screen', 'top', 'htop', 'btop'
        )
        if ($lowerName -in $interactiveNames) {
            return $true
        }

        $extraInteractive = Get-Variable -Name 'Osc7501InteractiveCommands' -Scope Global -ValueOnly -ErrorAction Ignore
        if ($null -ne $extraInteractive) {
            foreach ($entry in @($extraInteractive)) {
                if ([string]::IsNullOrWhiteSpace([string]$entry)) { continue }
                $customName = (__ShellInteg_GetCommandLeafName ([string]$entry)).ToLowerInvariant()
                if ($lowerName -eq $customName) {
                    return $true
                }
            }
        }

        switch ($lowerName) {
            { $_ -in @('pwsh', 'powershell') } {
                if ($HasPipedInput) { return $false }
                $sawNoExit = $false
                $sawNonInteractive = $false
                $sawBatchTarget = $false
                for ($i = 0; $i -lt $Arguments.Count; $i++) {
                    $norm = __ShellInteg_NormalizePowerShellOption -Argument $Arguments[$i] -AllowDoubleDash:($lowerName -eq 'pwsh')
                    $argument = $norm.Option
                    $hasInlineValue = $norm.HasInlineValue
                    if ($argument -eq '-?' -or
                        (__ShellInteg_IsOptionPrefix $argument '-Help' 2) -or
                        $argument -ceq '--help' -or
                        $argument -ceq '--version' -or
                        $argument -match '^(?i)-(?:s|sshs)$' -or
                        (__ShellInteg_IsOptionPrefix $argument '-SSHServerMode' 5)) {
                        return $false
                    }
                    if (__ShellInteg_IsOptionPrefix $argument '-Version' 2) {
                        if ($lowerName -eq 'pwsh' -or ((-not $hasInlineValue) -and (($i + 1) -ge $Arguments.Count))) {
                            return $false
                        }
                        if (-not $hasInlineValue) { $i++ }
                        continue
                    }
                    if (__ShellInteg_IsOptionPrefix $argument '-NoExit' 4) {
                        $sawNoExit = $true
                        continue
                    }
                    if (__ShellInteg_IsOptionPrefix $argument '-NonInteractive' 5) {
                        $sawNonInteractive = $true
                        continue
                    }
                    if ($argument -match '^(?i)-(?:e|ec)$' -or
                        (__ShellInteg_IsOptionPrefix $argument '-EncodedCommand' 3)) {
                        $sawBatchTarget = $true
                        if (-not $hasInlineValue) { $i++ }
                        continue
                    }
                    if ($argument -match '^(?i)-(?:ea|ep|ex|if|o|of|wd)$' -or
                        (__ShellInteg_IsOptionPrefix $argument '-EncodedArguments' 9) -or
                        (__ShellInteg_IsOptionPrefix $argument '-ExecutionPolicy' 3) -or
                        (__ShellInteg_IsOptionPrefix $argument '-ConfigurationName' 7) -or
                        (__ShellInteg_IsOptionPrefix $argument '-ConfigurationFile' 15) -or
                        (__ShellInteg_IsOptionPrefix $argument '-CustomPipeName' 3) -or
                        (__ShellInteg_IsOptionPrefix $argument '-SettingsFile' 3) -or
                        (__ShellInteg_IsOptionPrefix $argument '-InputFormat' 4) -or
                        (__ShellInteg_IsOptionPrefix $argument '-OutputFormat' 2) -or
                        (__ShellInteg_IsOptionPrefix $argument '-WindowStyle' 2) -or
                        (__ShellInteg_IsOptionPrefix $argument '-WorkingDirectory' 3) -or
                        (__ShellInteg_IsOptionPrefix $argument '-PSConsoleFile' 4)) {
                        if (-not $hasInlineValue) { $i++ }
                        continue
                    }
                    if ($argument -match '^(?i)-(?:c|cwa)$' -or
                        (__ShellInteg_IsOptionPrefix $argument '-Command' 3) -or
                        (__ShellInteg_IsOptionPrefix $argument '-CommandWithArgs' 9) -or
                        (__ShellInteg_IsOptionPrefix $argument '-File' 2)) {
                        $sawBatchTarget = $true
                        break
                    }
                    if ($argument -ceq '-' -or
                        $argument.StartsWith('--', [StringComparison]::Ordinal) -or
                        -not $argument.StartsWith('-', [StringComparison]::Ordinal)) {
                        $sawBatchTarget = $true
                        break
                    }
                }
                if ($sawNoExit) { return $true }
                if ($sawBatchTarget -or $sawNonInteractive) { return $false }
                return $true
            }
            'cmd' {
                if ($HasPipedInput) { return $false }
                for ($i = 0; $i -lt $Arguments.Count; $i++) {
                    $argument = $Arguments[$i]
                    if ($argument.StartsWith('/', [StringComparison]::Ordinal)) {
                        $switchMatches = [regex]::Matches($argument, '/([A-Za-z?])')
                        foreach ($m in $switchMatches) {
                            $sw = $m.Groups[1].Value
                            if ($sw -match '^(?i)k$') { return $true }
                            if ($sw -eq '?' -or $sw -match '^(?i)[cr]$') { return $false }
                        }
                    }
                }
                return $true
            }
            { $_ -in @('bash', 'sh', 'zsh', 'fish', 'dash') } {
                if ($HasPipedInput) { return $false }
                $sawExplicitInteractive = $false
                $sawReadStdin = $false
                $sawCommand = $false
                $commandString = $null
                $missingCommandArg = $false
                $hasPositionalScript = $false
                for ($i = 0; $i -lt $Arguments.Count; $i++) {
                    $argument = $Arguments[$i]
                    if ($argument -ceq '--' -or $argument -ceq '-') {
                        if (($i + 1) -lt $Arguments.Count) {
                            if ($sawCommand -and $null -eq $commandString) {
                                $commandString = $Arguments[$i + 1]
                            }
                            $hasPositionalScript = $true
                        }
                        break
                    }
                    if ($argument.StartsWith('--', [StringComparison]::Ordinal)) {
                        if ($argument -in @('--version', '--help', '--dump-strings', '--dump-po-strings', '--pretty-print')) {
                            return $false
                        }
                        if ($lowerName -eq 'fish' -and $argument -ceq '--no-execute') {
                            return $false
                        }
                        if ($argument -ceq '--interactive') {
                            $sawExplicitInteractive = $true
                            continue
                        }
                        if ($argument -ceq '--command') {
                            $sawCommand = $true
                            if ($lowerName -eq 'fish') {
                                if (($i + 1) -ge $Arguments.Count) {
                                    $missingCommandArg = $true
                                }
                                else {
                                    $commandString = $Arguments[$i + 1]
                                    $i++
                                }
                            }
                            continue
                        }
                        if ($argument.StartsWith('--command=', [StringComparison]::Ordinal)) {
                            $sawCommand = $true
                            $commandString = $argument.Substring(10)
                            continue
                        }
                        if ($lowerName -eq 'fish' -and $argument -in @('--init-command', '--debug', '--debug-output', '--features', '--profile', '--profile-startup')) {
                            $i++
                            continue
                        }
                        if ($argument -cin @('--rcfile', '--init-file')) {
                            $i++
                            continue
                        }
                        continue
                    }
                    if ($lowerName -ne 'fish' -and $argument -cmatch '^\+[A-Za-z]+$') {
                        for ($charIdx = 1; $charIdx -lt $argument.Length; $charIdx++) {
                            $ch = $argument[$charIdx]
                            if ($ch -ceq 'o' -or $ch -ceq 'O') {
                                if (($charIdx + 1) -eq $argument.Length) {
                                    $i++
                                }
                                break
                            }
                        }
                        continue
                    }
                    if ($argument -cmatch '^-[A-Za-z]+$') {
                        $consumeNextArg = $false
                        $fishConsumedCommand = $false
                        for ($charIdx = 1; $charIdx -lt $argument.Length; $charIdx++) {
                            $ch = $argument[$charIdx]
                            if ($lowerName -eq 'fish' -and ($ch -ceq 'h' -or $ch -ceq 'v' -or $ch -ceq 'n')) {
                                return $false
                            }
                            if ($lowerName -eq 'bash' -and $ch -ceq 'D') {
                                return $false
                            }
                            if ($ch -ceq 'c') {
                                $sawCommand = $true
                                if ($lowerName -eq 'fish') {
                                    if (($charIdx + 1) -lt $argument.Length) {
                                        $commandString = $argument.Substring($charIdx + 1)
                                        break
                                    }
                                    $consumeNextArg = $true
                                    $fishConsumedCommand = $true
                                    break
                                }
                            }
                            elseif ($ch -ceq 'i') {
                                $sawExplicitInteractive = $true
                            }
                            elseif ($ch -ceq 's') {
                                $sawReadStdin = $true
                            }
                            elseif ((($lowerName -ne 'fish') -and ($ch -ceq 'o' -or $ch -ceq 'O')) -or
                                (($lowerName -eq 'fish') -and ($ch -cmatch '^[Cdfop]$'))) {
                                if (($charIdx + 1) -lt $argument.Length) {
                                    break
                                }
                                $consumeNextArg = $true
                                break
                            }
                        }
                        if ($consumeNextArg) {
                            if ($fishConsumedCommand) {
                                if (($i + 1) -ge $Arguments.Count) {
                                    $missingCommandArg = $true
                                }
                                else {
                                    $commandString = $Arguments[$i + 1]
                                }
                            }
                            $i++
                        }
                        continue
                    }
                    if ($argument.StartsWith('-', [StringComparison]::Ordinal)) {
                        continue
                    }
                    if ($sawCommand -and $null -eq $commandString) {
                        $commandString = $argument
                    }
                    $hasPositionalScript = $true
                    break
                }
                if ($missingCommandArg) {
                    return $false
                }
                if ($sawCommand) {
                    if ($null -ne $commandString) {
                        return (__ShellInteg_IsSimpleInteractiveCommandString -CommandString $commandString -Depth ($Depth + 1))
                    }
                    return $false
                }
                if ($hasPositionalScript -and -not $sawExplicitInteractive -and -not $sawReadStdin) {
                    return $false
                }
                return $true
            }
            'wsl' {
                for ($i = 0; $i -lt $Arguments.Count; $i++) {
                    $argument = $Arguments[$i]
                    if ($argument -match '^(?:--list|-l|--status|--version|-v|--help|--shutdown|--terminate|-t|--unregister|--export|--import|--import-in-place|--update|--set-default|-s|--set-version|--set-default-version|--manage|--mount|--unmount|--uninstall|--no-launch|-n)$') {
                        return $false
                    }
                    if ($argument -match '^(?:-d|--distribution|--distribution-id|-u|--user|--cd|--shell-type)$') {
                        $i++
                        continue
                    }
                    if ($argument -match '^--(?:distribution|distribution-id|user|cd|shell-type)=') {
                        continue
                    }
                    if ($argument -match '^(?:--exec|-e|--)$') {
                        if (($i + 1) -ge $Arguments.Count) {
                            if ($argument -ceq '--') {
                                return (-not $HasPipedInput)
                            }
                            return $false
                        }
                        $targetName = $Arguments[$i + 1]
                        $targetArguments = if (($i + 2) -lt $Arguments.Count) {
                            @($Arguments[($i + 2)..($Arguments.Count - 1)])
                        }
                        else {
                            @()
                        }
                        return (__ShellInteg_IsInteractiveInvocation -CommandName $targetName -Arguments $targetArguments -Depth ($Depth + 1) -HasPipedInput:$HasPipedInput)
                    }
                    if ($argument -ceq '~' -or $argument.StartsWith('-', [StringComparison]::Ordinal)) {
                        continue
                    }
                    $targetArguments = if (($i + 1) -lt $Arguments.Count) {
                        @($Arguments[($i + 1)..($Arguments.Count - 1)])
                    }
                    else {
                        @()
                    }
                    return (__ShellInteg_IsInteractiveInvocation -CommandName $argument -Arguments $targetArguments -Depth ($Depth + 1) -HasPipedInput:$HasPipedInput)
                }
                if ($HasPipedInput) { return $false }
                return $true
            }
            'env' {
                $envArgs = New-Object 'System.Collections.Generic.List[string]'
                foreach ($a in $Arguments) {
                    $envArgs.Add([string]$a)
                }
                $splitCount = 0
                $targetIdx = -1
                for ($i = 0; $i -lt $envArgs.Count; $i++) {
                    $argument = $envArgs[$i]
                    if ($argument -ceq '--') {
                        $j = $i + 1
                        while ($j -lt $envArgs.Count -and $envArgs[$j] -cmatch '^[A-Za-z_][A-Za-z0-9_]*=') {
                            $j++
                        }
                        if ($j -lt $envArgs.Count) {
                            $targetIdx = $j
                        }
                        break
                    }
                    if ($argument -in @('--help', '--version')) {
                        return $false
                    }
                    $handledSplit = $false
                    $splitText = $null
                    $removeCount = 0
                    if ($argument -ceq '-S' -or $argument -ceq '--split-string' -or $argument -cmatch '^-[iv0]+S$') {
                        $handledSplit = $true
                        if (($i + 1) -lt $envArgs.Count) {
                            $splitText = $envArgs[$i + 1]
                            $removeCount = 2
                        }
                        else {
                            $splitText = ''
                            $removeCount = 1
                        }
                    }
                    elseif ($argument.StartsWith('--split-string=', [StringComparison]::Ordinal)) {
                        $handledSplit = $true
                        $splitText = $argument.Substring(15)
                        $removeCount = 1
                    }
                    elseif ($argument -cmatch '^-[iv0]*S(.+)$') {
                        $handledSplit = $true
                        $splitText = $Matches[1]
                        $removeCount = 1
                    }
                    if ($handledSplit) {
                        $splitCount++
                        if ($splitCount -gt 4) { return $false }
                        $envArgs.RemoveRange($i, $removeCount)
                        $expanded = @(__ShellInteg_SplitEnvString $splitText)
                        if ($expanded.Count -gt 0) {
                            $envArgs.InsertRange($i, [string[]]$expanded)
                        }
                        $i--
                        continue
                    }
                    if ($argument -in @('--unset', '--chdir') -or
                        $argument -cmatch '^-[iv0]*[uC]$') {
                        $i++
                        continue
                    }
                    if ($argument.StartsWith('-', [StringComparison]::Ordinal)) {
                        continue
                    }
                    if ($argument -cmatch '^[A-Za-z_][A-Za-z0-9_]*=') {
                        continue
                    }
                    $targetIdx = $i
                    break
                }
                if ($targetIdx -lt 0 -or $targetIdx -ge $envArgs.Count) {
                    return $false
                }
                $targetName = $envArgs[$targetIdx]
                $targetArguments = if (($targetIdx + 1) -lt $envArgs.Count) {
                    $tailCount = $envArgs.Count - ($targetIdx + 1)
                    $slice = New-Object string[] $tailCount
                    $envArgs.CopyTo($targetIdx + 1, $slice, 0, $tailCount)
                    $slice
                }
                else {
                    @()
                }
                return (__ShellInteg_IsInteractiveInvocation -CommandName $targetName -Arguments $targetArguments -Depth ($Depth + 1) -HasPipedInput:$HasPipedInput)
            }
        }
        return $false
    }

    function Global:__ShellInteg_IsInteractiveCommand {
        param($CommandAst, [int]$Depth = 0)
        $rawName = $CommandAst.GetCommandName()
        if ([string]::IsNullOrWhiteSpace($rawName)) { return $false }

        $hasPipedInput = (
            $CommandAst.Parent -is [System.Management.Automation.Language.PipelineAst] -and
            $CommandAst.Parent.PipelineElements.Count -gt 1 -and
            -not [object]::ReferenceEquals($CommandAst.Parent.PipelineElements[0], $CommandAst)
        )

        $argumentsList = @()
        for ($i = 1; $i -lt $CommandAst.CommandElements.Count; $i++) {
            $element = $CommandAst.CommandElements[$i]
            if ($element -is [System.Management.Automation.Language.StringConstantExpressionAst]) {
                $argumentsList += $element.Value
            }
            elseif ($element -is [System.Management.Automation.Language.ExpandableStringExpressionAst]) {
                $argumentsList += $element.Value
            }
            elseif ($element -is [System.Management.Automation.Language.CommandParameterAst]) {
                if ($element.Extent.Text -ceq '--') {
                    $argumentsList += '--'
                }
                else {
                    $argumentsList += ('-' + $element.ParameterName)
                    if ($null -ne $element.Argument) {
                        if ($element.Argument -is [System.Management.Automation.Language.StringConstantExpressionAst] -or
                            $element.Argument -is [System.Management.Automation.Language.ExpandableStringExpressionAst]) {
                            $argumentsList += $element.Argument.Value
                        }
                        else {
                            $argumentsList += $element.Argument.Extent.Text
                        }
                    }
                }
            }
            else {
                $argumentsList += $element.Extent.Text
            }
        }

        return (__ShellInteg_IsInteractiveInvocation -CommandName $rawName -Arguments $argumentsList -Depth $Depth -HasPipedInput:$hasPipedInput)
    }

    function Global:__ShellInteg_IsSynchronousScriptBlock {
        param($ScriptBlockAstNode)
        $blockParent = $ScriptBlockAstNode.Parent
        if ($null -eq $blockParent) { return $false }

        if ($blockParent -is [System.Management.Automation.Language.CommandAst] -and
            $blockParent.CommandElements.Count -ge 1 -and
            [object]::ReferenceEquals($blockParent.CommandElements[0], $ScriptBlockAstNode) -and
            $blockParent.InvocationOperator -in @(
                [System.Management.Automation.Language.TokenKind]::Ampersand,
                [System.Management.Automation.Language.TokenKind]::Dot
            )) {
            return $true
        }

        $consumerCommand = if ($blockParent -is [System.Management.Automation.Language.CommandParameterAst]) {
            if ($blockParent.ParameterName -match '^(?i)(?:InputObject|ArgumentList|Args)$') {
                return $false
            }
            $blockParent.Parent
        }
        else {
            $blockParent
        }
        if ($consumerCommand -is [System.Management.Automation.Language.CommandAst] -and
            $consumerCommand.CommandElements.Count -ge 1 -and
            -not [object]::ReferenceEquals($consumerCommand.CommandElements[0], $ScriptBlockAstNode)) {
            if ($blockParent -eq $consumerCommand) {
                for ($elemIdx = 1; $elemIdx -lt $consumerCommand.CommandElements.Count; $elemIdx++) {
                    if ([object]::ReferenceEquals($consumerCommand.CommandElements[$elemIdx], $ScriptBlockAstNode)) {
                        $prevElem = $consumerCommand.CommandElements[$elemIdx - 1]
                        if ($prevElem -is [System.Management.Automation.Language.CommandParameterAst] -and
                            $null -eq $prevElem.Argument -and
                            $prevElem.ParameterName -match '^(?i)(?:InputObject|ArgumentList|Args)$') {
                            return $false
                        }
                        break
                    }
                }
            }
            $consumerRaw = $consumerCommand.GetCommandName()
            if (-not [string]::IsNullOrWhiteSpace($consumerRaw)) {
                $consumerLeaf = (__ShellInteg_GetCommandLeafName $consumerRaw).ToLowerInvariant()
                $consumerFlags = @()
                foreach ($consumerElement in $consumerCommand.CommandElements) {
                    if ($consumerElement -is [System.Management.Automation.Language.CommandParameterAst]) {
                        $consumerFlags += ('-' + $consumerElement.ParameterName)
                    }
                }
                if ($consumerLeaf -in @('foreach-object', 'foreach', '%')) {
                    foreach ($flag in $consumerFlags) {
                        if ((__ShellInteg_IsOptionPrefix $flag '-Parallel' 3) -or
                            (__ShellInteg_IsOptionPrefix $flag '-AsJob' 3)) {
                            return $false
                        }
                    }
                    return $true
                }
                if ($consumerLeaf -in @('where-object', 'where', '?', 'measure-command')) {
                    return $true
                }
                if ($consumerLeaf -eq 'invoke-command') {
                    foreach ($flag in $consumerFlags) {
                        if ((__ShellInteg_IsOptionPrefix $flag '-AsJob' 3) -or
                            (__ShellInteg_IsOptionPrefix $flag '-InDisconnectedSession' 4) -or
                            (__ShellInteg_IsOptionPrefix $flag '-ComputerName' 3) -or
                            (__ShellInteg_IsOptionPrefix $flag '-Session' 2) -or
                            (__ShellInteg_IsOptionPrefix $flag '-HostName' 3) -or
                            (__ShellInteg_IsOptionPrefix $flag '-VMName' 4) -or
                            (__ShellInteg_IsOptionPrefix $flag '-VMId' 4) -or
                            (__ShellInteg_IsOptionPrefix $flag '-ContainerId' 4) -or
                            (__ShellInteg_IsOptionPrefix $flag '-SSHConnection' 4) -or
                            (__ShellInteg_IsOptionPrefix $flag '-ConnectionUri' 3) -or
                            (__ShellInteg_IsOptionPrefix $flag '-SSHTransport' 5) -or
                            $flag -in @('-cn', '-s', '-cu')) {
                            return $false
                        }
                    }
                    return $true
                }
            }
        }

        if ($blockParent -is [System.Management.Automation.Language.InvokeMemberExpressionAst] -and
            -not [object]::ReferenceEquals($blockParent.Expression, $ScriptBlockAstNode) -and
            $blockParent.Member.Extent.Text -match '^(?:ForEach|Where)$') {
            return $true
        }

        $unwrapped = $ScriptBlockAstNode
        while ($null -ne $unwrapped.Parent) {
            if ($unwrapped.Parent -is [System.Management.Automation.Language.CommandExpressionAst] -and
                [object]::ReferenceEquals($unwrapped.Parent.Expression, $unwrapped) -and
                $unwrapped.Parent.Parent -is [System.Management.Automation.Language.PipelineAst] -and
                $unwrapped.Parent.Parent.PipelineElements.Count -eq 1 -and
                $unwrapped.Parent.Parent.Parent -is [System.Management.Automation.Language.ParenExpressionAst]) {
                $unwrapped = $unwrapped.Parent.Parent.Parent
                continue
            }
            if ($unwrapped.Parent -is [System.Management.Automation.Language.ParenExpressionAst]) {
                $unwrapped = $unwrapped.Parent
                continue
            }
            break
        }
        if ($unwrapped.Parent -is [System.Management.Automation.Language.InvokeMemberExpressionAst] -and
            [object]::ReferenceEquals($unwrapped.Parent.Expression, $unwrapped) -and
            $unwrapped.Parent.Member.Extent.Text -match '^(?:Invoke|InvokeReturnAsIs)$') {
            return $true
        }

        return $false
    }

    function Global:__ShellInteg_ClassifyCommand {
        param([string]$Line)
        if ([string]::IsNullOrWhiteSpace($Line)) {
            return @{ IsCommentOnly = $true; Skip = $true; Label = '' }
        }
        try {
            $tokens = $null
            $parseErrors = $null
            $ast = [System.Management.Automation.Language.Parser]::ParseInput(
                $Line, [ref]$tokens, [ref]$parseErrors)

            $hasCodeToken = $false
            foreach ($token in $tokens) {
                if ($token.Kind -notin @('Comment', 'NewLine', 'EndOfInput')) {
                    $hasCodeToken = $true
                    break
                }
            }
            if (-not $hasCodeToken -and $parseErrors.Count -eq 0) {
                return @{ IsCommentOnly = $true; Skip = $true; Label = '' }
            }
            if ($parseErrors.Count -gt 0) {
                return @{ IsCommentOnly = $false; Skip = $false; Label = 'Command' }
            }

            $allCommands = $ast.FindAll({
                param($node)
                $node -is [System.Management.Automation.Language.CommandAst]
            }, $true)

            $foregroundCommands = @()
            foreach ($commandAst in $allCommands) {
                $isForeground = $true
                $parent = $commandAst.Parent
                while ($null -ne $parent) {
                    if ($parent -is [System.Management.Automation.Language.PipelineAst] -and
                        $parent.PSObject.Properties['Background'] -and $parent.Background) {
                        $isForeground = $false
                        break
                    }
                    if ($parent -is [System.Management.Automation.Language.FunctionDefinitionAst] -or
                        $parent -is [System.Management.Automation.Language.TypeDefinitionAst]) {
                        $isForeground = $false
                        break
                    }
                    if ($parent -is [System.Management.Automation.Language.ScriptBlockExpressionAst] -and
                        -not (__ShellInteg_IsSynchronousScriptBlock $parent)) {
                        $isForeground = $false
                        break
                    }
                    $parent = $parent.Parent
                }
                if ($isForeground) {
                    $foregroundCommands += $commandAst
                }
            }

            if ($null -ne $ast.EndBlock) {
                foreach ($stmt in $ast.EndBlock.Statements) {
                    if ($stmt -is [System.Management.Automation.Language.ExitStatementAst]) {
                        return @{ IsCommentOnly = $false; Skip = $true; Label = 'exit' }
                    }
                }
            }

            foreach ($commandAst in $foregroundCommands) {
                if (__ShellInteg_IsInteractiveCommand $commandAst) {
                    $rawName = $commandAst.GetCommandName()
                    $baseName = __ShellInteg_GetCommandLeafName $rawName
                    if (-not [string]::IsNullOrWhiteSpace($baseName)) {
                        return @{ IsCommentOnly = $false; Skip = $true; Label = $baseName }
                    }
                    return @{ IsCommentOnly = $false; Skip = $true; Label = 'Command' }
                }
            }

            $selectedCommand = $null
            $skipLabelCommands = @(
                'cd', 'set-location', 'push-location', 'pushd', 'pop-location', 'popd',
                'foreach-object', 'foreach', '%', 'measure-command'
            )
            foreach ($commandAst in $foregroundCommands) {
                $rawName = $commandAst.GetCommandName()
                if ([string]::IsNullOrWhiteSpace($rawName)) { continue }
                $baseName = __ShellInteg_GetCommandLeafName $rawName
                if ($baseName.ToLowerInvariant() -notin $skipLabelCommands) {
                    $selectedCommand = $commandAst
                    break
                }
            }
            if (-not $selectedCommand -and $foregroundCommands.Count -gt 0) {
                $selectedCommand = $foregroundCommands[0]
            }

            if ($selectedCommand) {
                $rawName = $selectedCommand.GetCommandName()
                if (-not [string]::IsNullOrWhiteSpace($rawName)) {
                    $baseName = __ShellInteg_GetCommandLeafName $rawName
                    $lowerName = $baseName.ToLowerInvariant()
                    $label = $baseName
                    $multiVerbTools = @(
                        'git', 'cmake', 'ctest', 'cargo', 'dotnet', 'npm',
                        'winget', 'gh', 'pwsh', 'powershell', 'python', 'py'
                    )
                    if ($lowerName -in $multiVerbTools -and $selectedCommand.CommandElements.Count -ge 2) {
                        $secondElement = $selectedCommand.CommandElements[1]
                        if ($secondElement -is [System.Management.Automation.Language.CommandParameterAst] -and
                            $secondElement.ParameterName -match '^[A-Za-z0-9_-]{1,20}$') {
                            $extentText = $secondElement.Extent.Text
                            $flagToken = if ($extentText -match '^-{1,2}[A-Za-z0-9_-]{1,20}$') {
                                $extentText
                            }
                            else {
                                '-' + $secondElement.ParameterName
                            }
                            $label = "$baseName $flagToken"
                        }
                        elseif ($secondElement -is [System.Management.Automation.Language.StringConstantExpressionAst] -and
                            $secondElement.Value -match '^[A-Za-z0-9_-]{1,20}$') {
                            $label = "$baseName $($secondElement.Value)"
                        }
                    }
                    return @{ IsCommentOnly = $false; Skip = $false; Label = $label }
                }
            }
        }
        catch {
        }
        return @{ IsCommentOnly = $false; Skip = $false; Label = 'Command' }
    }

    # PowerShell 7 drops parser failures before prompt runs, leaving no
    # observable status there. Retain the submitted line at the PSReadLine
    # boundary without changing what is returned to the engine.
    #
    # This boundary is also where we re-arm (see __ShellInteg_Rearm): it runs
    # once per command, BEFORE the user's command executes, so it cannot
    # disturb the $? that the next prompt reads.
    if ($Global:__ShellInteg_CanInspectErrors) {
        function Global:__ShellInteg_GetResumeTarget {
            param([string]$line)
            if ($Global:__ShellInteg_ReadingLine) { return }
            $tokens = $null
            $parseErrors = $null
            $ast = [System.Management.Automation.Language.Parser]::ParseInput(
                $line, [ref]$tokens, [ref]$parseErrors)
            if ($parseErrors.Count -ne 0 -or $null -eq $ast.EndBlock -or
                $ast.BeginBlock -or $ast.ProcessBlock -or $ast.ParamBlock -or
                $ast.EndBlock.Statements.Count -ne 1) { return }
            $pipeline = $ast.EndBlock.Statements[0]
            if ($pipeline -isnot [System.Management.Automation.Language.PipelineAst] -or
                $pipeline.PipelineElements.Count -ne 1) { return }
            if ($pipeline.PSObject.Properties['Background'] -and $pipeline.Background) { return }
            $command = $pipeline.PipelineElements[0]
            if ($command -isnot [System.Management.Automation.Language.CommandAst] -or
                $command.InvocationOperator -eq [System.Management.Automation.Language.TokenKind]::Dot) { return }
            if ($command.GetCommandName() -notmatch '^(?:.*[\\/])?(copilot|claude|gemini|codex|opencode|agy)(?:\.(?:exe|cmd|bat))?$') { return }
            $resumeAgent = $Matches[1].ToLowerInvariant()
            if ($resumeAgent -eq 'agy') { $resumeAgent = 'antigravity' }
            $arguments = @()
            for ($i = 1; $i -lt $command.CommandElements.Count; $i++) {
                $element = $command.CommandElements[$i]
                if ($element -isnot [System.Management.Automation.Language.StringConstantExpressionAst]) { return }
                $arguments += $element
            }
            $resumeSession = $null
            if ($resumeAgent -eq 'codex') {
                if ($arguments.Count -lt 2 -or
                    $arguments[0].StringConstantType -ne [System.Management.Automation.Language.StringConstantType]::BareWord -or
                    $arguments[0].Value -cne 'resume') { return }
                $resumeSession = $arguments[1].Value
            }
            else {
                $flag = if ($resumeAgent -eq 'opencode') { '--session' }
                        elseif ($resumeAgent -eq 'antigravity') { '--conversation' }
                        else { '--resume' }
                for ($i = 0; $i -lt $arguments.Count; $i++) {
                    # Quoted IDs are allowed, but a wholly quoted argument is
                    # not a resume flag. Preserve the AST's quote boundary.
                    if ($arguments[$i].StringConstantType -ne [System.Management.Automation.Language.StringConstantType]::BareWord) { continue }
                    $argument = $arguments[$i].Value
                    if ($argument -ceq '--') { break }
                    if ($argument -ceq $flag) {
                        if ($null -ne $resumeSession -or $i + 1 -ge $arguments.Count) { return }
                        $resumeSession = $arguments[++$i].Value
                    }
                    elseif ($argument.StartsWith($flag + '=', [StringComparison]::Ordinal)) {
                        if ($null -ne $resumeSession) { return }
                        $resumeSession = $argument.Substring($flag.Length + 1)
                    }
                }
            }
            if ($null -eq $resumeSession -or $resumeSession.Length -gt 256 -or
                $resumeSession.StartsWith('-', [StringComparison]::Ordinal) -or
                $resumeSession -notmatch '\A[A-Za-z0-9_.:-]+\z' -or
                $resumeSession.StartsWith('sidekick-', [StringComparison]::Ordinal)) { return }
            return @{ Agent = $resumeAgent; SessionId = $resumeSession }
        }
    }

    function Global:__ShellInteg_NewReadLineWrapper {
        param([scriptblock]$__ShellInteg_InnerReadLine)
        return {
            $__lastSuccess = $?
            if ($Global:__ShellInteg_ReadingLine) {
                if ($__lastSuccess) { $null = $true }
                else { Get-Variable '__ShellInteg_NoSuchVariable__' -ErrorAction Ignore }
                return (& $__ShellInteg_InnerReadLine @args)
            }
            __ShellInteg_Rearm
            $__promptOwned = $false
            if ($null -ne $Global:__ShellInteg_Wrapper) {
                $__curPrompt = $function:global:prompt
                if ($__curPrompt -eq $Global:__ShellInteg_Wrapper) {
                    $__promptOwned = $true
                }
                elseif ($null -ne $Global:__ShellInteg_Wrappers -and $null -ne $__curPrompt) {
                    $__knownPrompt = $null
                    if ($Global:__ShellInteg_Wrappers.TryGetValue($__curPrompt, [ref]$__knownPrompt)) {
                        $__promptOwned = $true
                    }
                }
            }
            $Global:__ShellInteg_ReadingLine = $true
            try {
                if ($__lastSuccess) { $null = $true }
                else { Get-Variable '__ShellInteg_NoSuchVariable__' -ErrorAction Ignore }
                $line = & $__ShellInteg_InnerReadLine @args
            }
            finally {
                $Global:__ShellInteg_ReadingLine = $false
            }
            $Global:__ShellInteg_LastSubmittedLine =
                if ($line -is [string]) { $line } else { $null }
            if ((-not $Global:__ShellInteg_SshOnly) -and ($line -is [string])) {
                $resume = __ShellInteg_GetResumeTarget $line
                if ($null -ne $resume) {
                    $resumeMark = '{0}]9001;Resume;{1};{2}{3}' -f
                        $Global:__ShellInteg_ESC, $resume.Agent, $resume.SessionId,
                        $Global:__ShellInteg_BEL
                    [Console]::Write($resumeMark)
                }
            }
            if ($__promptOwned -and $line -is [string] -and -not [string]::IsNullOrWhiteSpace($line)) {
                $commandInfo = __ShellInteg_ClassifyCommand $line
                if (-not $commandInfo.IsCommentOnly) {
                    # Clear any retained completion/error before starting a new command.
                    [Console]::Write("$($Global:__ShellInteg_ESC)]7501;state=clear$($Global:__ShellInteg_BEL)")
                    if (-not $commandInfo.Skip) {
                        $Global:__ShellInteg_StatusPending = $true
                        $Global:__ShellInteg_StatusLabel = $commandInfo.Label
                        $Global:__ShellInteg_StatusStopwatch = [System.Diagnostics.Stopwatch]::StartNew()
                        $shellApplication = if ($PSVersionTable['PSEdition'] -eq 'Core') { 'pwsh' } else { 'powershell' }
                        $encodedMessage = __ShellInteg_EncodeStatusMessage $commandInfo.Label
                        $messageField = if ($encodedMessage) { ":msg=$encodedMessage" } else { '' }
                        [Console]::Write("$($Global:__ShellInteg_ESC)]7501;app=${shellApplication}:state=working${messageField}$($Global:__ShellInteg_BEL)")
                    }
                    else {
                        $Global:__ShellInteg_StatusPending = $false
                        $Global:__ShellInteg_StatusLabel = $null
                        $Global:__ShellInteg_StatusStopwatch = $null
                    }
                }
                else {
                    $Global:__ShellInteg_StatusPending = $false
                    $Global:__ShellInteg_StatusLabel = $null
                    $Global:__ShellInteg_StatusStopwatch = $null
                }
            }
            elseif ($__promptOwned) {
                # Empty prompt submit or aborted ReadLine (Ctrl+C) clears any retained Done/Error badge.
                [Console]::Write("$($Global:__ShellInteg_ESC)]7501;state=clear$($Global:__ShellInteg_BEL)")
                $Global:__ShellInteg_StatusPending = $false
                $Global:__ShellInteg_StatusLabel = $null
                $Global:__ShellInteg_StatusStopwatch = $null
            }
            else {
                if ($Global:__ShellInteg_StatusPending) {
                    [Console]::Write("$($Global:__ShellInteg_ESC)]7501;state=clear$($Global:__ShellInteg_BEL)")
                }
                $Global:__ShellInteg_StatusPending = $false
                $Global:__ShellInteg_StatusLabel = $null
                $Global:__ShellInteg_StatusStopwatch = $null
            }
            return $line
        }.GetNewClosure()
    }

    function Global:__ShellInteg_RemoveDeferredReadLineHook {
        if ($null -eq $Global:__ShellInteg_LookupHook) { return }
        try {
            if ([object]::ReferenceEquals($ExecutionContext.SessionState.InvokeCommand.PostCommandLookupAction, $Global:__ShellInteg_LookupHook)) {
                $ExecutionContext.SessionState.InvokeCommand.PostCommandLookupAction = $Global:__ShellInteg_PrevLookupAction
            }
        }
        catch {
        }
        $Global:__ShellInteg_LookupHook = $null
        $Global:__ShellInteg_PrevLookupAction = $null
    }

    function Global:__ShellInteg_EnsureDeferredReadLineHook {
        if (-not $Global:__ShellInteg_CanInspectErrors) { return }
        if ($Global:__ShellInteg_ReadLineWrapped) { return }
        if ($null -ne $Global:__ShellInteg_LookupHook) { return }
        if ($null -ne (__ShellInteg_GetGlobalFunction 'PSConsoleHostReadLine')) { return }
        try {
            $prevLookup = $ExecutionContext.SessionState.InvokeCommand.PostCommandLookupAction
            $Global:__ShellInteg_PrevLookupAction = $prevLookup
            $hookScript = {
                param($CommandName, $CommandLookupEventArgs)
                $__savedSuccess = $?
                if ($Global:__ShellInteg_InLookupHook) { return }
                $Global:__ShellInteg_InLookupHook = $true
                try {
                    if ($null -ne $prevLookup) {
                        try { $prevLookup.Invoke($CommandName, $CommandLookupEventArgs) } catch {}
                    }
                    if ((-not $Global:__ShellInteg_Rendering) -and
                        ($CommandName -ieq 'prompt' -or $CommandName -ieq 'PSConsoleHostReadLine')) {
                        $targetGlobalInfo = if ($CommandName -ieq 'prompt') {
                            __ShellInteg_GetGlobalFunction 'prompt'
                        }
                        else {
                            __ShellInteg_GetGlobalFunction 'PSConsoleHostReadLine'
                        }
                        $resolvedCmd = if ($null -ne $CommandLookupEventArgs) { $CommandLookupEventArgs.Command } else { $null }
                        $isTargetGlobal = (
                            $null -ne $resolvedCmd -and
                            $null -ne $targetGlobalInfo -and
                            $resolvedCmd -is [System.Management.Automation.FunctionInfo] -and
                            [object]::ReferenceEquals($resolvedCmd.ScriptBlock, $targetGlobalInfo.ScriptBlock) -and
                            [object]::ReferenceEquals($resolvedCmd.Module, $targetGlobalInfo.Module)
                        )
                        if ($isTargetGlobal) {
                            $__preSb = $targetGlobalInfo.ScriptBlock
                            __ShellInteg_Rearm
                            $updatedGlobalInfo = if ($CommandName -ieq 'prompt') {
                                __ShellInteg_GetGlobalFunction 'prompt'
                            }
                            else {
                                __ShellInteg_GetGlobalFunction 'PSConsoleHostReadLine'
                            }
                            if ($null -ne $CommandLookupEventArgs -and
                                $null -ne $updatedGlobalInfo -and
                                (-not [object]::ReferenceEquals($updatedGlobalInfo.ScriptBlock, $__preSb)) -and
                                ($null -eq $CommandLookupEventArgs.CommandScriptBlock -or
                                    [object]::ReferenceEquals($CommandLookupEventArgs.CommandScriptBlock, $__preSb))) {
                                $CommandLookupEventArgs.CommandScriptBlock = $updatedGlobalInfo.ScriptBlock
                            }
                            if ($null -ne (__ShellInteg_GetGlobalFunction 'PSConsoleHostReadLine')) {
                                __ShellInteg_RemoveDeferredReadLineHook
                            }
                        }
                    }
                }
                finally {
                    $Global:__ShellInteg_InLookupHook = $false
                }
                if ($__savedSuccess) { $null = $true }
                else { Get-Variable '__ShellInteg_NoSuchVariable__' -ErrorAction Ignore }
            }.GetNewClosure()
            $ExecutionContext.SessionState.InvokeCommand.PostCommandLookupAction = $hookScript
            $Global:__ShellInteg_LookupHook = $ExecutionContext.SessionState.InvokeCommand.PostCommandLookupAction
        }
        catch {
            $Global:__ShellInteg_LookupHook = $null
            $Global:__ShellInteg_PrevLookupAction = $null
        }
    }

    function Global:__ShellInteg_EnsureReadLineWrapped {
        if (-not $Global:__ShellInteg_CanInspectErrors) { return }
        $readLineItem = __ShellInteg_GetGlobalFunction 'PSConsoleHostReadLine'
        if ($null -eq $readLineItem) {
            $Global:__ShellInteg_ReadLineWrapped = $false
            __ShellInteg_EnsureDeferredReadLineHook
            return
        }
        if ($readLineItem.Options -match 'ReadOnly|Constant') {
            __ShellInteg_RemoveDeferredReadLineHook
            return
        }
        $currentReadLine = $function:global:PSConsoleHostReadLine
        if ($null -eq $currentReadLine) { return }
        if ($null -ne $Global:__ShellInteg_ReadLineWrapper -and
            $currentReadLine -eq $Global:__ShellInteg_ReadLineWrapper) {
            $Global:__ShellInteg_ReadLineWrapped = $true
            __ShellInteg_RemoveDeferredReadLineHook
            return
        }
        if ($null -ne $Global:__ShellInteg_ReadLineWrappers) {
            $known = $null
            if ($Global:__ShellInteg_ReadLineWrappers.TryGetValue($currentReadLine, [ref]$known)) {
                $Global:__ShellInteg_ReadLineWrapper = $currentReadLine
                $Global:__ShellInteg_ReadLineWrapped = $true
                __ShellInteg_RemoveDeferredReadLineHook
                return
            }
        }
        try {
            if ($null -eq (Get-Variable -Name '__ShellInteg_OriginalPSConsoleHostReadLine' -Scope Global -ValueOnly -ErrorAction Ignore)) {
                $Global:__ShellInteg_OriginalPSConsoleHostReadLine = $currentReadLine
            }
            $wrapper = __ShellInteg_NewReadLineWrapper $currentReadLine
            if ($null -ne $Global:__ShellInteg_ReadLineWrappers) {
                $Global:__ShellInteg_ReadLineWrappers.Add($wrapper, $true)
            }
            Set-Item Function:\global:PSConsoleHostReadLine $wrapper -ErrorAction Stop
            $Global:__ShellInteg_ReadLineWrapper = $wrapper
            $Global:__ShellInteg_ReadLineWrapped = $true
            __ShellInteg_RemoveDeferredReadLineHook
        }
        catch {
            # Leave ReadLine untouched if it is ReadOnly/Constant.
        }
    }

    function Global:__ShellInteg_GetLastExitCode {
        # $? still reflects the *user's* last command here because this
        # is the very first call inside the prompt function.
        if ($? -eq $True) { return 0 }
        # $? is False -> the last command failed. Preserve a real non-zero
        # native exit code. PowerShell-level errors leave the previous value
        # untouched, while command-not-found can leave it null because no
        # native process started; zero/null therefore use a numeric sentinel.
        $lastNativeExit = Get-Variable -Name 'LASTEXITCODE' -ValueOnly -ErrorAction Ignore
        if ($null -ne $lastNativeExit -and $lastNativeExit -ne 0) {
            return $lastNativeExit
        }
        return -1
    }

    function Global:__ShellInteg_IsDriveSwitchFailure {
        param($ast, $errorRecord)
        if ($ErrorActionPreference -ne 'Continue' -or
            $errorRecord.FullyQualifiedErrorId -cne 'DriveNotFound,Microsoft.PowerShell.Commands.SetLocationCommand' -or
            $errorRecord.InvocationInfo.MyCommand -isnot [System.Management.Automation.CmdletInfo] -or
            $errorRecord.InvocationInfo.MyCommand.ImplementingType.FullName -cne 'Microsoft.PowerShell.Commands.SetLocationCommand') {
            return $false
        }
        # ErrorRecords do not retain whether an ErrorAction default suppressed
        # their display. Leave these configurations to the normal $? path.
        foreach ($key in $PSDefaultParameterValues.Keys) {
            if ($key -notlike '*:*') { continue }
            $parameterPattern = ($key -split ':', 2)[1]
            if ($parameterPattern -and
                ('ErrorAction' -like $parameterPattern -or 'ea' -like $parameterPattern)) { return $false }
        }
        if ($null -eq $ast.EndBlock -or $ast.BeginBlock -or
            $ast.ProcessBlock -or $ast.ParamBlock -or
            $ast.UsingStatements.Count -ne 0 -or
            $ast.EndBlock.Statements.Count -ne 1) { return $false }
        $pipeline = $ast.EndBlock.Statements[0]
        if ($pipeline -isnot [System.Management.Automation.Language.PipelineAst] -or
            $pipeline.PipelineElements.Count -ne 1) { return $false }
        if ($pipeline.PSObject.Properties['Background'] -and $pipeline.Background) { return $false }
        $command = $pipeline.PipelineElements[0]
        if ($command -isnot [System.Management.Automation.Language.CommandAst] -or
            $command.InvocationOperator -ne [System.Management.Automation.Language.TokenKind]::Unknown -or
            $command.CommandElements.Count -ne 1 -or
            $command.Redirections.Count -ne 0) { return $false }
        $name = $command.GetCommandName()
        if ($name -notmatch '\A[A-Za-z]:\z' -or
            $errorRecord.TargetObject -ine $name.Substring(0, 1)) { return $false }
        $function = Get-Command -Name $name -ErrorAction Ignore
        $definition = 'Set-Location $MyInvocation.MyCommand.Name'
        return $function -is [System.Management.Automation.FunctionInfo] -and
            $function.Definition.Trim() -ceq $definition -and
            $errorRecord.InvocationInfo.Line.Trim() -ceq $definition
    }

    $__osc7501PromptTemplate = {
        # ── Capture exit code FIRST — before anything else can clobber $? ──
        $gle = $(__ShellInteg_GetLastExitCode)

        # Only the outermost wrapper emits command marks.
        if ($Global:__ShellInteg_Rendering) {
            if (-not $Global:__ShellInteg_CanInspectErrors) {
                if ($Global:__ShellInteg_PrevPrompt) {
                    return (& $Global:__ShellInteg_PrevPrompt)
                }
                return ''
            }
            if ($gle -eq 0) { $null = $true }
            else { Get-Variable '__ShellInteg_NoSuchVariable__' -ErrorAction Ignore }
            return (& $__ShellInteg_OriginalPrompt)
        }

        try {
            $submittedLine = $Global:__ShellInteg_LastSubmittedLine
            # GetNewClosure creates a module with its own error list.
            $errorRecord = if ($Global:Error.Count -gt 0) { $Global:Error[0] } else { $null }
            $entry = Get-History -Count 1
            $loc = $executionContext.SessionState.Path.CurrentLocation
            $shellName = if ($PSVersionTable['PSEdition'] -eq 'Core') { 'pwsh' } else { 'powershell' }
            $E = $Global:__ShellInteg_ESC
            $B = $Global:__ShellInteg_BEL

            $prefix = ''
            $suffix = ''

            # ── Previous command finished (OSC 133;D with exit code) ──
            $historyAdvanced = ($null -ne $entry) -and ($entry.Id -ne $Global:__ShellInteg_LastHistoryId)
            $newErrorRecord = $Global:__ShellInteg_CanInspectErrors -and
                $null -ne $errorRecord -and
                -not [object]::ReferenceEquals($errorRecord, $Global:__ShellInteg_LastErrorRecord)
            $inputHadParserError = $false
            $inputHadDriveSwitchError = $false
            if ($Global:__ShellInteg_CanInspectErrors -and
                $gle -eq 0 -and
                $null -ne $submittedLine -and
                ($newErrorRecord -or -not $historyAdvanced)) {
                $tokens = $null
                $parseErrors = $null
                $inputAst = [System.Management.Automation.Language.Parser]::ParseInput(
                    $submittedLine,
                    [ref]$tokens,
                    [ref]$parseErrors)
                $inputHadParserError = $parseErrors.Count -gt 0
                if (-not $inputHadParserError -and $newErrorRecord) {
                    $inputHadDriveSwitchError = __ShellInteg_IsDriveSwitchFailure $inputAst $errorRecord
                }
            }
            if ($inputHadParserError -and $gle -eq 0) {
                $gle = -1
            }
            if ($inputHadDriveSwitchError -and $gle -eq 0) {
                $gle = -1
            }
            $newUntrackedError = -not $historyAdvanced -and $gle -ne 0 -and $newErrorRecord
            $commandCompleted = $historyAdvanced -or $newUntrackedError -or $inputHadParserError
            $wasStopped = $historyAdvanced -and ($null -ne $entry) -and
                ([string]$entry.ExecutionStatus -eq 'Stopped')

            if ((-not $Global:__ShellInteg_SshOnly) -and $commandCompleted) {
                $prefix += "${E}]133;D;${gle}${B}"
            }

            # ── Report OSC 7501 outcome BEFORE OSC 133;A releases the lease ──
            if ($Global:__ShellInteg_StatusPending) {
                $label = if ($Global:__ShellInteg_StatusLabel) { $Global:__ShellInteg_StatusLabel } else { 'Command' }
                $elapsedSeconds = if ($Global:__ShellInteg_StatusStopwatch) {
                    $Global:__ShellInteg_StatusStopwatch.Stop()
                    $Global:__ShellInteg_StatusStopwatch.Elapsed.TotalSeconds
                }
                else {
                    0.0
                }
                $minimumDoneSeconds = __ShellInteg_GetMinimumDoneSeconds

                if ((-not $commandCompleted) -or $wasStopped) {
                    $prefix += "${E}]7501;state=clear${B}"
                }
                elseif ($gle -ne 0) {
                    $encodedMessage = __ShellInteg_EncodeStatusMessage "$label (exit $gle)"
                    $messageField = if ($encodedMessage) { ":msg=$encodedMessage" } else { '' }
                    $prefix += "${E}]7501;app=${shellName}:state=error${messageField}${B}"
                }
                elseif ($elapsedSeconds -ge $minimumDoneSeconds) {
                    $wholeSeconds = [int][Math]::Floor($elapsedSeconds)
                    $doneMessage = if ($wholeSeconds -ge 60) {
                        $durationText = '{0}m {1:D2}s' -f [int][Math]::Floor($wholeSeconds / 60), ($wholeSeconds % 60)
                        "$label ($durationText)"
                    }
                    elseif ($wholeSeconds -ge 1) {
                        "$label (${wholeSeconds}s)"
                    }
                    else {
                        $label
                    }
                    $encodedMessage = __ShellInteg_EncodeStatusMessage $doneMessage
                    $messageField = if ($encodedMessage) { ":msg=$encodedMessage" } else { '' }
                    $prefix += "${E}]7501;app=${shellName}:state=done${messageField}${B}"
                }
                # When a completed fast command falls under $minimumDoneSeconds, do not
                # emit root state=clear: the immediately following OSC 133;A calls
                # ProgramStatus::Store::PromptStarted(), clearing transient shell
                # working records while preserving app-reported Done/Error results.
                $Global:__ShellInteg_StatusPending = $false
                $Global:__ShellInteg_StatusLabel = $null
                $Global:__ShellInteg_StatusStopwatch = $null
            }

            # ── Prompt started (OSC 133;A) ──
            $prefix += "${E}]133;A${B}"

            if (-not $Global:__ShellInteg_SshOnly) {
                # ── Report current working directory (OSC 9;9) ──
                $prefix += "${E}]9;9;`"${loc}`"${B}"

                # ── Report shell identity (OSC 9001;ShellType) ──
                # Emitted every prompt so the terminal always knows which shell owns
                # the pane, even after a nested shell (e.g. wsl) exits and PowerShell
                # repaints its prompt. PSEdition 'Core' is pwsh 7+, 'Desktop' is
                # Windows PowerShell 5.1.
                $prefix += "${E}]9001;ShellType;${shellName};$($PSVersionTable.PSVersion)${B}"
            }

            # ── Prompt ended, command input starts (OSC 133;B) ──
            $suffix = "${E}]133;B${B}"

            # ── Restore a success/failure signal for the prompt we wrap ──
            # Our work above has overwritten $?, so a prompt that reads it (Oh My
            # Posh's status segment, starship, posh-git) would wrongly see success.
            # $? cannot be assigned, but it mirrors the last statement: looking up
            # a variable that does not exist fails WITHOUT touching $Error, and a
            # trivial assignment succeeds. This must be the statement immediately
            # before the delegation.
            #
            # The value restored is derived from $gle, not the literal $? the
            # engine had: parser and drive-switch checks can turn a $?-true
            # command into $gle -1. That is deliberate - $gle is the same failure signal
            # reported in OSC 133;D, so the wrapped prompt and the terminal agree
            # on whether the command failed.
            $Global:__ShellInteg_Rendering = $true
            try {
                if ($gle -eq 0) { $null = $true }
                else { Get-Variable '__ShellInteg_NoSuchVariable__' -ErrorAction Ignore }
                # ── Delegate to the user's ORIGINAL prompt — visual output is theirs ──
                # Failures are caught HERE, at the delegation, so the wrapped prompt
                # is invoked exactly once per render. Letting it escape to the outer
                # catch would run it a second time and duplicate its side effects.
                # An empty result is correct: the host then supplies its own prompt.
                try     { $originalOutput = & $__ShellInteg_OriginalPrompt }
                catch   { $originalOutput = '' }
            }
            finally { $Global:__ShellInteg_Rendering = $false }

            try { __ShellInteg_EnsureReadLineWrapped } catch {}

            $Global:__ShellInteg_LastHistoryId = if ($entry) { $entry.Id } else { -1 }
            $Global:__ShellInteg_LastErrorRecord = if ($Global:Error.Count -gt 0) { $Global:Error[0] } else { $null }
            $Global:__ShellInteg_LastSubmittedLine = $null

            return "${prefix}${originalOutput}${suffix}"
        }
        catch {
            # FAIL SAFE for failures in OUR OWN code above (Get-History, the
            # parser probe, string building). The wrapped prompt has its own
            # catch at the delegation, so reaching here means it has NOT yet
            # been invoked for this render - delegating now keeps it at exactly
            # one invocation.
            #
            # Nested wrappers must not emit marks during fallback rendering.
            $Global:__ShellInteg_Rendering = $true
            try { return (& $__ShellInteg_OriginalPrompt) }
            catch {
                # The wrapped prompt itself threw. Return an empty string and
                # let the HOST fall back to its own built-in prompt. Do not
                # fabricate one: this wrapper never alters the visible prompt,
                # and a hand-rolled "PS <cwd>> " is only an imitation of the
                # real default, which differs by host and edition.
                return ''
            }
            finally { $Global:__ShellInteg_Rendering = $false }
        }
    }

    if ($Global:__ShellInteg_CanInspectErrors) {
        $Global:__ShellInteg_PromptTemplate = $__osc7501PromptTemplate
        $Global:__ShellInteg_Wrappers = New-Object 'System.Runtime.CompilerServices.ConditionalWeakTable[System.Management.Automation.ScriptBlock,System.Object]'
        function Global:__ShellInteg_NewWrapper {
            param([scriptblock]$__ShellInteg_OriginalPrompt)
            # Capture this parameter for the template's unqualified delegate lookup.
            return $Global:__ShellInteg_PromptTemplate.GetNewClosure()
        }
        $Global:__ShellInteg_Wrapper = __ShellInteg_NewWrapper $Global:__ShellInteg_OriginalPrompt
        $Global:__ShellInteg_Wrappers.Add($Global:__ShellInteg_Wrapper, $true)
    }
    else {
        $Global:__ShellInteg_Wrapper = $__osc7501PromptTemplate
    }
    $__osc7501PromptItem = __ShellInteg_GetGlobalFunction 'prompt'
    if ($null -eq $__osc7501PromptItem -or ($__osc7501PromptItem.Options -notmatch 'ReadOnly|Constant')) {
        try {
            Set-Item Function:\global:prompt $Global:__ShellInteg_Wrapper -ErrorAction Stop
        }
        catch {
            # Leave prompt untouched if it is ReadOnly/Constant.
        }
    }
    }
    finally {
        Remove-Variable -Name '__osc7501*' -ErrorAction Ignore
    }
}

Remove-Variable -Name '__osc7501*' -ErrorAction Ignore

# Recognize restored wrappers as well as the most recent one. Weak keys avoid
# retaining every transient renderer for the lifetime of an interactive shell.
function Global:__ShellInteg_Rearm {
    __ShellInteg_EnsureReadLineWrapped

    # An absent registry variable identifies a pre-closure session; do not migrate it.
    if (-not (Get-Variable -Name __ShellInteg_Wrappers -Scope Global -ErrorAction Ignore)) { return }
    if ($null -eq $Global:__ShellInteg_Wrapper) { return }
    $current = $function:global:prompt
    if ($null -eq $current) { return }
    if ($current -eq $Global:__ShellInteg_Wrapper) { return }
    $promptItem = __ShellInteg_GetGlobalFunction 'prompt'
    if ($null -ne $promptItem -and ($promptItem.Options -match 'ReadOnly|Constant')) { return }

    # Best-effort. This runs from PSConsoleHostReadLine, so a throw here would
    # break the input path, and at script load, where it would break profile
    # sourcing. `prompt` can legitimately be ReadOnly or Constant in a hardened
    # profile, which makes Set-Item raise SessionStateUnauthorizedAccessException.
    # Shell integration is a convenience; never let it take the shell down.
    try {
        # ConstrainedLanguage cannot use closures; retain the shared-delegate path.
        if (-not $Global:__ShellInteg_CanInspectErrors) {
            if ($current -ne $Global:__ShellInteg_OriginalPrompt) {
                $Global:__ShellInteg_PrevPrompt = $Global:__ShellInteg_OriginalPrompt
                $Global:__ShellInteg_OriginalPrompt = $current
            }
            Set-Item Function:\global:prompt $Global:__ShellInteg_Wrapper -ErrorAction Stop
            return
        }
        $known = $null
        if ($Global:__ShellInteg_Wrappers.TryGetValue($current, [ref]$known)) {
            $Global:__ShellInteg_Wrapper = $current
            return
        }
        $wrapper = __ShellInteg_NewWrapper $current
        $Global:__ShellInteg_Wrappers.Add($wrapper, $true)
        Set-Item Function:\global:prompt $wrapper -ErrorAction Stop
        $Global:__ShellInteg_Wrapper = $wrapper
    }
    catch {
        # Leave whatever prompt is installed alone; try again next command.
    }
}

__ShellInteg_EnsureReadLineWrapped
__ShellInteg_Rearm
