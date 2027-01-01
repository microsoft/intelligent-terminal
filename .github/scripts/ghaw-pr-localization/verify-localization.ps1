# Copyright (c) Microsoft Corporation.
# Licensed under the MIT license.

param(
    [Parameter(Mandatory)][ValidatePattern('^[0-9a-f]{40}$')][string]$ComparisonBase,
    [Parameter(Mandatory)][ValidatePattern('^[0-9a-f]{40}$')][string]$ExpectedHead,
    [Parameter(Mandatory)][string]$SnapshotDirectory,
    [switch]$Inventory,
    [string]$OutputJson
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

$script:recordedChecks = [Collections.Generic.List[object]]::new()

function Confirm-Check($result) {
    $script:recordedChecks.Add($result)
    switch -CaseSensitive ($result.status) {
        PASS { return }
        FIXABLE {
            if ($script:status -ceq 'PASS') { $script:status = 'FIXABLE' }
            $result | ConvertTo-Json -Depth 10 -Compress | Write-Host
        }
        default {
            if ($OutputJson) {
                $script:status = $result.status
                $result | ConvertTo-Json -Depth 10 -Compress | Write-Host
                return
            }
            throw "$($result.check) cannot complete: $($result | ConvertTo-Json -Depth 10 -Compress)"
        }
    }
}

function Write-Finding([string]$message) {
    if ($script:status -ceq 'PASS') { $script:status = 'FIXABLE' }
    $script:recordedChecks.Add([ordered]@{ check = 'Snapshot-Invariant'; status = 'FIXABLE'; message = $message })
    Write-Host "FIXABLE: $message"
}

$resource = '^(?:src/cascadia/.+/Resources/.+\.resw|tools/wta/locales/[^/]+\.yml)$'
$directSource = '^src/cascadia/.+/Resources/[^/]+\.resw$'
$target = '^(?:(?<dir>src/cascadia/.+/Resources)/(?<locale>[^/]+)/(?<name>[^/]+\.resw)|(?<dir>tools/wta/locales)/(?<locale>[^/]+)(?<name>\.yml))$'

function Get-ResourceLocation([string]$path) {
    if ($path -cmatch $target) {
        $dir, $locale, $name = $Matches.dir, $Matches.locale, $Matches.name
        $primary = if ($path.EndsWith('.yml')) { "$dir/en-US.yml" } else { "$dir/en-US/$name" }
        return @{ Primary = $primary; Direct = if ($path.EndsWith('.resw')) { "$dir/$name" }
                  Locale = $locale; Authority = $locale -ieq 'en-US' }
    }
    if ($path -cmatch $directSource) {
        $slash = $path.LastIndexOf('/')
        return @{ Primary = $path.Insert($slash, '/en-US'); Direct = $path; Authority = $true }
    }
}

function Get-Inventory($changed, $root) {
    $unsupported = [Collections.Generic.List[object]]::new()
    $families = [Collections.Generic.Dictionary[string, object]]::new([StringComparer]::Ordinal)
    foreach ($path in $changed) {
        if ($path -cnotmatch '(?i:\.resw$|^tools/wta/locales/.+\.ya?ml$)') { continue }
        $location = Get-ResourceLocation $path
        if (-not $location -or ($location.Authority -and $path -cnotin @($location.Primary, $location.Direct))) {
            $unsupported.Add(@{ path = $path; reason = 'Unsupported resource layout' })
            continue
        }
        if (-not $families.ContainsKey($location.Primary)) {
            $families[$location.Primary] = @{
                direct = $location.Direct; authorities = [Collections.Generic.List[string]]::new()
                targetEdits = [Collections.Generic.List[string]]::new()
                targets = [Collections.Generic.SortedDictionary[string, object]]::new([StringComparer]::Ordinal)
            }
        }
        $family = $families[$location.Primary]
        if ($location.Authority) { $family.authorities.Add($path) } else { $family.targetEdits.Add($path) }
    }
    $known = @{}
    if ($families.Count) {
        foreach ($snapshot in @('base', 'head')) {
            $revision = if ($snapshot -eq 'base') { $ComparisonBase } else { $ExpectedHead }
            $known[$snapshot] = [Collections.Generic.HashSet[string]]::new([StringComparer]::Ordinal)
            $tree = ((git ls-tree -r --name-only -z $revision -- src/cascadia tools/wta/locales) -join "`n").Split(
                [char]0, [StringSplitOptions]::RemoveEmptyEntries)
            foreach ($path in $tree) {
                if ($path -cnotmatch $resource) { continue }
                $location = Get-ResourceLocation $path
                if (-not $location -or -not $families.ContainsKey($location.Primary)) { continue }
                [void]$known[$snapshot].Add($path)
                if ($location.Authority) { continue }
                $family = $families[$location.Primary]
                if (-not $family.targets.ContainsKey($path)) {
                    $family.targets[$path] = @{ path = $path; locale = $location.Locale; base = $false; head = $false }
                }
                $family.targets[$path][$snapshot] = $true
            }
        }
    }
    $entries = [Collections.Generic.List[object]]::new()
    $targets = [Collections.Generic.HashSet[string]]::new([StringComparer]::Ordinal)
    $locales = [Collections.Generic.HashSet[string]]::new([StringComparer]::Ordinal)
    $updatedCount = $deletedCount = 0
    foreach ($primary in [Collections.Generic.SortedSet[string]]::new($families.Keys, [StringComparer]::Ordinal)) {
        $family = $families[$primary]
        $candidates = @($primary, $family.direct | Where-Object { $_ })
        $before = $candidates | Where-Object { $known.base.Contains($_) } | Select-Object -First 1
        $after = $candidates | Where-Object { $known.head.Contains($_) } | Select-Object -First 1
        $entry = @{
            baseAuthority = $before; headAuthority = $after; changedKeys = @(); deletedKeys = @()
            targets = @(); changedTargetPaths = @($family.targetEdits.ToArray()); status = 'checked'
        }
        if (-not ($before -or $after)) {
            $entry.status = 'unsupported-missing-authority'
        } elseif (-not $family.authorities.Count) {
            $entry.status = 'skipped-target-only'
        } else {
            try {
                $oldEntries = if ($before) {
                    Export-ResourceSnapshots $ComparisonBase "$root/base" @($before)
                    (Read-LocalizationFile (Join-Path "$root/base" $before)).Entries
                } else { @{} }
                $newEntries = if ($after) {
                    Export-ResourceSnapshots $ExpectedHead "$root/head" @($after)
                    (Read-LocalizationFile (Join-Path "$root/head" $after)).Entries
                } else { @{} }
                foreach ($authority in $family.authorities) {
                    if ($authority -cnotin @($before, $after)) {
                        $unsupported.Add(@{ path = $authority; reason = 'Not the effective locale authority' })
                    }
                }
                $keys = @(Get-ChangedKeys $oldEntries $newEntries)
                $entry.changedKeys = @($keys | Where-Object { $newEntries.ContainsKey($_) })
                $entry.deletedKeys = @($keys | Where-Object { -not $newEntries.ContainsKey($_) })
                if ($keys.Count) {
                    $entry.targets = @($family.targets.Values)
                    if (-not $entry.targets.Count) { $entry.status = 'unsupported-no-tracked-counterparts' }
                    foreach ($counterpart in $entry.targets) {
                        [void]$targets.Add($counterpart.path)
                        [void]$locales.Add($counterpart.locale)
                    }
                    $updatedCount += $entry.changedKeys.Count
                    $deletedCount += $entry.deletedKeys.Count
                } else { $entry.status = 'skipped-no-key-change' }
            } catch {
                $entry.status = 'unsupported-authority-snapshot'
            }
        }
        $entries.Add($entry)
    }
    $status = if ($unsupported.Count -or @($entries | Where-Object { $_.status.StartsWith('unsupported-') }).Count) {
        'partial'
    } elseif (-not $entries.Count) { 'skipped-no-resources' } else { 'complete' }
    return @{
        status = $status; families = $entries.ToArray(); unsupported = $unsupported.ToArray()
        counts = @{ changedKeys = $updatedCount; deletedKeys = $deletedCount
                    affectedTrackedTargets = $targets.Count; affectedTrackedLocales = $locales.Count }
    }
}

$changed = ((git diff --no-ext-diff --no-textconv --no-renames --name-only -z $ComparisonBase $ExpectedHead --) -join "`n").Split(
    [char]0, [StringSplitOptions]::RemoveEmptyEntries)
if ($Inventory) {
    $root = New-Item -ItemType Directory -Path $SnapshotDirectory
    try { Get-Inventory $changed $root.FullName | ConvertTo-Json -Depth 10 -Compress }
    finally { Remove-Item -LiteralPath $root.FullName -Recurse -Force }
    return
}
$paths = @($changed | Where-Object { $_ -cmatch $resource })
if (-not $paths) { throw 'No changed localization files were available for snapshot checks.' }

$sources = [Collections.Generic.Dictionary[string, hashtable]]::new([StringComparer]::Ordinal)
foreach ($path in $paths) {
    $location = Get-ResourceLocation $path
    if (-not $location) { throw "Unsupported resource layout: $path." }
    if (-not $location.Authority) { $sources[$path] = $location }
}

if ($OutputJson) {
    # When English source files change without their tracked counterpart files
    # changing, include affected tracked counterparts so pre-staged JSON covers
    # key, placeholder, lock, and pseudo-locale parity checks.
    $changedSet = [Collections.Generic.HashSet[string]]::new([string[]]$paths, [StringComparer]::Ordinal)
    $invDir = New-Item -ItemType Directory -Path (Join-Path ([IO.Path]::GetTempPath()) ("l10n-inv-" + [guid]::NewGuid()))
    try {
        $inv = Get-Inventory $changed $invDir.FullName
        foreach ($family in $inv.families) {
            if (-not ($family.changedKeys.Count -or $family.deletedKeys.Count)) { continue }
            foreach ($counterpart in $family.targets) {
                if ($counterpart.head -and $changedSet.Add($counterpart.path)) {
                    $paths += $counterpart.path
                    $loc = Get-ResourceLocation $counterpart.path
                    if ($loc -and -not $loc.Authority) { $sources[$counterpart.path] = $loc }
                }
            }
        }
    } finally {
        Remove-Item -LiteralPath $invDir.FullName -Recurse -Force -ErrorAction SilentlyContinue
    }
}

$root = New-Item -ItemType Directory -Path $SnapshotDirectory
$baseline = Join-Path $root.FullName 'base'
$head = Join-Path $root.FullName 'head'
$status = 'PASS'
try {
    $snapshotPaths = @($paths + @($sources.Values | ForEach-Object { $_.Primary; if ($_.Direct) { $_.Direct } }))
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
        $source = Join-Path $head $pair.Primary
        $oldSource = Join-Path $baseline $pair.Primary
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
    if ($OutputJson) {
        $payload = [ordered]@{
            comparisonBase = $ComparisonBase
            expectedHead = $ExpectedHead
            status = $status
            changedPaths = @($paths)
            checks = @($script:recordedChecks.ToArray())
        }
        [IO.Directory]::CreateDirectory((Split-Path -Parent $OutputJson)) | Out-Null
        [IO.File]::WriteAllText($OutputJson, ($payload | ConvertTo-Json -Depth 10))
        if ($status -cnotin @('PASS', 'FIXABLE')) {
            throw "Localization snapshot checks incomplete ($status); see $OutputJson."
        }
    }
    if ($env:GITHUB_OUTPUT) { "snapshot_status=$status" >> $env:GITHUB_OUTPUT }
} finally {
    Remove-Item -LiteralPath $root.FullName -Recurse -Force
}
