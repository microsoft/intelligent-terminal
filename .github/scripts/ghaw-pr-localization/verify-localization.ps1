# Copyright (c) Microsoft Corporation.
# Licensed under the MIT license.

param(
    [Parameter(Mandatory)][ValidatePattern('^[0-9a-f]{40}$')][string]$ComparisonBase,
    [Parameter(Mandatory)][ValidatePattern('^[0-9a-f]{40}$')][string]$ExpectedHead,
    [Parameter(Mandatory)][string]$OutputDirectory
)

$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true
. "$PSScriptRoot/../../skills/ensure-localization/scripts/localization_checks.ps1"

function Assert-Pass($result) {
    if ($result.status -cne 'PASS') {
        $result | ConvertTo-Json -Depth 10 -Compress | Write-Host
        throw "$($result.check) did not pass."
    }
}

function Get-DiffPaths([string[]]$Revisions) {
    ((git diff --cached --no-renames --name-only -z @Revisions --) -join "`n").Split(
        [char]0, [StringSplitOptions]::RemoveEmptyEntries)
}

function Get-ChangedKeys($before, $after) {
    foreach ($key in Get-ScopeKeys $before $after) {
        $previousEntry = $before[$key] | ConvertTo-Json -Compress
        $currentEntry = $after[$key] | ConvertTo-Json -Compress
        if (-not [string]::Equals($previousEntry, $currentEntry, [StringComparison]::Ordinal)) {
            $key
        }
    }
}

$output = Get-Content -LiteralPath (Join-Path $OutputDirectory 'agent_output.json') -Raw | ConvertFrom-Json
$items = @($output.items)
if ($output.errors -or $items.Count -ne 1 -or $items[0].type -cnotin @('noop', 'push_to_pull_request_branch')) {
    throw 'Localization did not complete: require exactly one native noop or push outcome, without errors.'
}

# With patch-format: am, gh-aw publishes the patch captured by the safe-output
# tool, not any subsequent agent edits. Refuse ambiguous or alternate transport.
$patches = @(Get-ChildItem -LiteralPath $OutputDirectory -Filter 'aw-*.patch')
$bundles = @(Get-ChildItem -LiteralPath $OutputDirectory -Filter 'aw-*.bundle')
$push = $items[0].type -ceq 'push_to_pull_request_branch'
if ($bundles.Count -or $patches.Count -ne [int]$push -or
    ($push -and ($patches[0].PSIsContainer -or $patches[0].LinkType))) {
    throw 'Expected exactly one native patch for a push and no patch for a noop.'
}
if ($push) {
    # gh-aw stamps this header on incremental patches from the configured base.
    # Only the mail header counts, not arbitrary text in the patch body.
    $baseHeaders = @(foreach ($line in [IO.File]::ReadLines($patches[0].FullName)) {
        if ($line -eq '') { break }
        if ($line.StartsWith('X-GH-AW-Base-Commit:')) { $line }
    })
    if ($baseHeaders.Count -ne 1 -or $baseHeaders[0] -ine "X-GH-AW-Base-Commit: $ExpectedHead") {
        throw 'The native patch must record the expected PR head as its base.'
    }
}

$root = Join-Path ([IO.Path]::GetTempPath()) "localization-$([guid]::NewGuid())"
$tree = Join-Path $root 'candidate'
$baseline = Join-Path $root 'baseline'
$archive = Join-Path $root 'baseline.zip'
$resource = '^(?:src/cascadia/.+/Resources/.+\.resw|tools/wta/locales/[^/]+\.yml)$'
$directSource = '^src/cascadia/.+/Resources/[^/]+\.resw$'
$target = '^(?:(?<dir>src/cascadia/.+/Resources)/(?<locale>[^/]+)/(?<name>[^/]+\.resw)|(?<dir>tools/wta/locales)/(?<locale>[^/]+)(?<name>\.yml))$'

try {
    git -c "core.hooksPath=$root/hooks-disabled" worktree add --quiet --detach $tree $ExpectedHead
    Push-Location $tree
    try {
        $repairs = @()
        if ($push) {
            git apply --index --whitespace=nowarn -- $patches[0].FullName
            $repairs = @(Get-DiffPaths @($ExpectedHead))
            if (-not $repairs -or ($repairs | Where-Object { $_ -cnotmatch $target -or $Matches.locale -ieq 'en-US' })) {
                throw 'The native patch must change localized targets only.'
            }
        }
        $resourcePaths = [string[]]@(@(Get-DiffPaths @($ComparisonBase)) + $repairs |
            Where-Object { $_ -cmatch $resource })
        if (-not $resourcePaths) { throw 'No changed localization files were available for verification.' }
        $paths = [Collections.Generic.SortedSet[string]]::new($resourcePaths, [StringComparer]::Ordinal)

        $sources = [Collections.Generic.Dictionary[string, hashtable]]::new([StringComparer]::Ordinal)
        foreach ($path in $paths) {
            if ($path -cmatch $target) {
                if ($Matches.locale -ieq 'en-US') { continue }
                $locale = $Matches.locale
                $source = if ($path.EndsWith('.yml')) { "$($Matches.dir)/en-US.yml" }
                    else { "$($Matches.dir)/en-US/$($Matches.name)" }
                $direct = "$($Matches.dir)/$($Matches.name)"
                $sources[$path] = @{ Path = $source; Direct = $direct; Locale = $locale }
            } elseif ($path -cnotmatch $directSource) {
                throw "Unsupported resource layout: $path."
            }
        }
        $snapshotPaths = @(@($paths) + @($sources.Values | ForEach-Object { $_.Path; $_.Direct }))
        $existing = ((git --literal-pathspecs ls-tree -r --name-only -z $ComparisonBase -- @snapshotPaths) -join "`n").Split(
            [char]0, [StringSplitOptions]::RemoveEmptyEntries)
        if ($existing) {
            git --literal-pathspecs archive --format=zip "--output=$archive" $ComparisonBase -- @existing
            Expand-Archive -LiteralPath $archive -DestinationPath $baseline
        }

        foreach ($path in $paths) {
            $original = Join-Path $baseline $path
            $candidatePath = Join-Path $tree $path
            $resourceInfo = Get-Item -LiteralPath $candidatePath -ErrorAction SilentlyContinue
            if ($resourceInfo -and ($resourceInfo.LinkType -or $resourceInfo.PSIsContainer)) { throw "Not a regular resource: $path" }
            if ($resourceInfo) {
                Assert-Pass (Test-ResourceSyntax -File $candidatePath)
                $encoding = @{ File = $candidatePath }
                if (Test-Path -LiteralPath $original -PathType Leaf) { $encoding.OriginalFile = $original }
                Assert-Pass (Test-ResourceEncoding @encoding)
            } elseif (Test-Path -LiteralPath $original -PathType Leaf) {
                # Deletions have historical evidence only.
                Assert-Pass (Test-ResourceSyntax -File $original)
                Assert-Pass (Test-ResourceEncoding -File $original -OriginalFile $original)
            }

            if (-not $sources.ContainsKey($path)) { continue }
            $pair = $sources[$path]
            $source = Join-Path $tree $pair.Path
            $oldSource = Join-Path $baseline $pair.Path
            if ($path.EndsWith('.resw') -and -not (Test-Path -LiteralPath $source)) {
                $direct = Join-Path $tree $pair.Direct
                if (Test-Path -LiteralPath $direct -PathType Leaf) { $source = $direct }
                if (-not (Test-Path -LiteralPath $oldSource)) { $oldSource = Join-Path $baseline $pair.Direct }
            }
            if (-not (Test-Path -LiteralPath $source -PathType Leaf)) {
                if (-not $resourceInfo -and (Test-Path -LiteralPath $oldSource -PathType Leaf)) { continue }
                throw "Missing source authority for $path."
            }
            if (-not $resourceInfo) { throw "Missing localized target: $path." }

            $sourceEntries = (Read-LocalizationFile $source).Entries
            $targetEntries = (Read-LocalizationFile $candidatePath).Entries
            $oldSourceEntries = if (Test-Path -LiteralPath $oldSource) { (Read-LocalizationFile $oldSource).Entries } else { @{} }
            $oldTargetEntries = if (Test-Path -LiteralPath $original) { (Read-LocalizationFile $original).Entries } else { @{} }
            $changedKeys = [string[]]@(Get-ChangedKeys $oldSourceEntries $sourceEntries; Get-ChangedKeys $oldTargetEntries $targetEntries)
            $keys = [Collections.Generic.SortedSet[string]]::new($changedKeys, [StringComparer]::Ordinal)
            foreach ($key in $keys) {
                if (-not $sourceEntries.ContainsKey($key) -and $targetEntries.ContainsKey($key)) {
                    throw "Stale localized key '$key' in $path."
                }
            }
            $keys = @($keys | Where-Object { $sourceEntries.ContainsKey($_) })
            if (-not $keys) { continue }
            $argsForPair = @{ SourceFile = $source; TargetFile = $candidatePath; Keys = $keys }
            Assert-Pass (Test-RequiredKeys @argsForPair)
            Assert-Pass (Test-PlaceholderParity @argsForPair)
            Assert-Pass (Test-LockedContent @argsForPair -Locale $pair.Locale)
            if ($pair.Locale -in $script:SupportedPseudoLocales) {
                Assert-Pass (Test-PseudoLocale @argsForPair -Locale $pair.Locale)
            }
        }
        Write-Host "Localization file verification PASS: $($paths.Count) changed paths (base $ComparisonBase, head $ExpectedHead, outcome $($items[0].type))."
    } finally { Pop-Location }
} finally {
    if (Test-Path -LiteralPath $tree) { git worktree remove --force $tree }
    if (Test-Path -LiteralPath $root) { Remove-Item -LiteralPath $root -Recurse -Force }
}
