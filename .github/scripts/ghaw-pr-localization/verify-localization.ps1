# Copyright (c) Microsoft Corporation.
# Licensed under the MIT license.

param(
    [Parameter(Mandatory)][ValidatePattern('^[0-9a-f]{40}$')][string]$ComparisonBase,
    [Parameter(Mandatory)][ValidatePattern('^[0-9a-f]{40}$')][string]$ExpectedHead,
    [Parameter(Mandatory)][string]$SnapshotDirectory
)

$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true
. "$PSScriptRoot/../../skills/ensure-localization/scripts/localization_checks.ps1"

function Get-ChangedKeys($before, $after) {
    foreach ($key in Get-ScopeKeys $before $after) {
        $previousEntry = $before[$key] | ConvertTo-Json -Compress
        $currentEntry = $after[$key] | ConvertTo-Json -Compress
        if (-not [string]::Equals($previousEntry, $currentEntry, [StringComparison]::Ordinal)) {
            $key
        }
    }
}

function Export-ResourceSnapshots($revision, $destination, [string[]]$paths) {
    $tree = ((git --literal-pathspecs ls-tree -r -z $revision -- @paths) -join "`n").Split(
        [char]0, [StringSplitOptions]::RemoveEmptyEntries)
    foreach ($entry in $tree) {
        if ($entry -cnotmatch '^100(?:644|755) blob ([a-f0-9]{40})\t(.+)$') {
            throw "Expected a regular resource blob: $entry"
        }
        $blob, $path = $Matches[1], $Matches[2]
        $file = Join-Path $destination $path
        [IO.Directory]::CreateDirectory((Split-Path -Parent $file)) | Out-Null
        git cat-file blob $blob > $file
    }
}

function Confirm-Check($result) {
    switch -CaseSensitive ($result.status) {
        PASS { return }
        FIXABLE {
            $script:status = 'FIXABLE'
            $result | ConvertTo-Json -Depth 10 -Compress | Write-Host
        }
        default { throw "$($result.check) cannot complete: $($result | ConvertTo-Json -Depth 10 -Compress)" }
    }
}

function Write-Finding([string]$message) {
    $script:status = 'FIXABLE'
    Write-Host "FIXABLE: $message"
}

$resource = '^(?:src/cascadia/.+/Resources/.+\.resw|tools/wta/locales/[^/]+\.yml)$'
$directSource = '^src/cascadia/.+/Resources/[^/]+\.resw$'
$target = '^(?:(?<dir>src/cascadia/.+/Resources)/(?<locale>[^/]+)/(?<name>[^/]+\.resw)|(?<dir>tools/wta/locales)/(?<locale>[^/]+)(?<name>\.yml))$'
$changed = ((git diff --no-ext-diff --no-textconv --no-renames --name-only -z $ComparisonBase $ExpectedHead --) -join "`n").Split(
    [char]0, [StringSplitOptions]::RemoveEmptyEntries)
$paths = @($changed | Where-Object { $_ -cmatch $resource })
if (-not $paths) { throw 'No changed localization files were available for snapshot checks.' }

$sources = [Collections.Generic.Dictionary[string, hashtable]]::new([StringComparer]::Ordinal)
foreach ($path in $paths) {
    if ($path -cmatch $target) {
        if ($Matches.locale -ieq 'en-US') { continue }
        $source = if ($path.EndsWith('.yml')) { "$($Matches.dir)/en-US.yml" }
            else { "$($Matches.dir)/en-US/$($Matches.name)" }
        $sources[$path] = @{ Path = $source; Direct = "$($Matches.dir)/$($Matches.name)"; Locale = $Matches.locale }
    } elseif ($path -cnotmatch $directSource) {
        throw "Unsupported resource layout: $path."
    }
}

$root = New-Item -ItemType Directory -Path $SnapshotDirectory
$baseline = Join-Path $root.FullName 'base'
$head = Join-Path $root.FullName 'head'
$status = 'PASS'
try {
    $snapshotPaths = @($paths + @($sources.Values | ForEach-Object { $_.Path; $_.Direct }))
    Export-ResourceSnapshots $ComparisonBase $baseline $snapshotPaths
    Export-ResourceSnapshots $ExpectedHead $head $snapshotPaths
    foreach ($path in $paths) {
        $original = Join-Path $baseline $path
        $current = Join-Path $head $path
        $exists = Test-Path -LiteralPath $current -PathType Leaf
        $existed = Test-Path -LiteralPath $original -PathType Leaf
        if ($exists) {
            Confirm-Check (Test-ResourceSyntax -File $current)
            $encoding = @{ File = $current }
            if ($existed) { $encoding.OriginalFile = $original }
            Confirm-Check (Test-ResourceEncoding @encoding)
        } elseif ($existed) {
            # Deletions have historical evidence only.
            Confirm-Check (Test-ResourceSyntax -File $original)
            Confirm-Check (Test-ResourceEncoding -File $original -OriginalFile $original)
        } else {
            throw "Missing both resource snapshots for $path."
        }

        if (-not $sources.ContainsKey($path)) { continue }
        $pair = $sources[$path]
        $source = Join-Path $head $pair.Path
        $oldSource = Join-Path $baseline $pair.Path
        if ($path.EndsWith('.resw')) {
            if (-not (Test-Path -LiteralPath $source)) { $source = Join-Path $head $pair.Direct }
            if (-not (Test-Path -LiteralPath $oldSource)) { $oldSource = Join-Path $baseline $pair.Direct }
        }
        $sourceExists = Test-Path -LiteralPath $source -PathType Leaf
        $sourceExisted = Test-Path -LiteralPath $oldSource -PathType Leaf
        if (-not $sourceExists) {
            if ($exists) { Write-Finding "Missing source authority for $path." }
            elseif (-not $sourceExisted) { throw "Missing historical source authority for $path." }
            continue
        }
        if (-not $exists) {
            Write-Finding "Missing localized target: $path."
            continue
        }

        $sourceEntries = (Read-LocalizationFile $source).Entries
        $targetEntries = (Read-LocalizationFile $current).Entries
        $oldSourceEntries = if ($sourceExisted) { (Read-LocalizationFile $oldSource).Entries } else { @{} }
        $oldTargetEntries = if ($existed) { (Read-LocalizationFile $original).Entries } else { @{} }
        $changedKeys = [string[]]@(Get-ChangedKeys $oldSourceEntries $sourceEntries; Get-ChangedKeys $oldTargetEntries $targetEntries)
        $keys = [Collections.Generic.SortedSet[string]]::new($changedKeys, [StringComparer]::Ordinal)
        foreach ($key in $keys) {
            if (-not $sourceEntries.ContainsKey($key) -and $targetEntries.ContainsKey($key)) {
                Write-Finding "Stale localized key '$key' in $path."
            }
        }
        $sourceKeys = @($keys | Where-Object { $sourceEntries.ContainsKey($_) })
        if (-not $sourceKeys) { continue }
        Confirm-Check (Test-RequiredKeys -SourceFile $source -TargetFile $current -Keys $sourceKeys)
        $comparable = @($sourceKeys | Where-Object { $targetEntries.ContainsKey($_) })
        if (-not $comparable) { continue }
        $pairArgs = @{ SourceFile = $source; TargetFile = $current; Keys = $comparable }
        Confirm-Check (Test-PlaceholderParity @pairArgs)
        Confirm-Check (Test-LockedContent @pairArgs -Locale $pair.Locale)
        if ($pair.Locale -in $script:SupportedPseudoLocales) {
            Confirm-Check (Test-PseudoLocale @pairArgs -Locale $pair.Locale)
        }
    }
    Write-Host "Localization snapshot checks ${status}: $($paths.Count) changed paths (base $ComparisonBase, head $ExpectedHead)."
    if ($env:GITHUB_OUTPUT) { "snapshot_status=$status" >> $env:GITHUB_OUTPUT }
} finally {
    Remove-Item -LiteralPath $root.FullName -Recurse -Force
}
