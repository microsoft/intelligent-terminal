# Copyright (c) Microsoft Corporation.
# Licensed under the MIT license.

$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true
. "$PSScriptRoot/localization_checks.ps1"

$revisions = @{
    'head' = $env:LOCALIZATION_HEAD
    'review-base' = $env:LOCALIZATION_REVIEW_BASE
    'comparison-base' = $env:LOCALIZATION_COMPARISON_BASE
}
foreach ($revision in $revisions.Values) {
    if ($revision -cnotmatch '^[0-9a-f]{40}$') { throw 'Missing trusted localization revision.' }
}
$requests = ConvertFrom-Json -InputObject ([Console]::In.ReadToEnd()) -AsHashtable -NoEnumerate
if ($requests -isnot [array] -or $requests.Count -notin (1..128)) {
    throw 'Expected an array of 1 to 128 check requests.'
}
$root = New-Item -ItemType Directory -Path (Join-Path $env:RUNNER_TEMP "localization-checks-$([guid]::NewGuid())")
$files = [Collections.Generic.Dictionary[string,string]]::new([StringComparer]::Ordinal)

function Get-Snapshot([string]$Path, [string]$At = 'head') {
    if ($Path -cnotmatch '^(src/cascadia/(?:[^/\\\x00-\x1f]+/)+Resources/(?:[^/\\\x00-\x1f]+/)*[^/\\\x00-\x1f]+\.resw|tools/wta/locales/[^/\\\x00-\x1f]+\.yml)$' -or
        $Path -match '(^|/)\.\.?(/|$)' -or -not $revisions.ContainsKey($At)) {
        throw 'Expected a localization resource path and a known snapshot.'
    }
    $spec = '{0}:{1}' -f $revisions[$At], $Path
    if (!$files.ContainsKey($spec)) {
        $entries = @(git -C $env:GITHUB_WORKSPACE --literal-pathspecs ls-tree --full-tree -z $revisions[$At] -- $Path)
        $entryPattern = '^100(?:644|755) blob ([a-f0-9]{40})\t' + [regex]::Escape($Path) + '\x00$'
        if ($entries.Count -ne 1 -or $entries[0] -cnotmatch $entryPattern) {
            throw "Expected a regular resource at ${At}: $Path"
        }
        $blob = $Matches[1]
        $directory = Join-Path $root.FullName $files.Count
        [IO.Directory]::CreateDirectory($directory) | Out-Null
        $file = Join-Path $directory ([IO.Path]::GetFileName($Path))
        git -C $env:GITHUB_WORKSPACE cat-file blob $blob > $file
        $files[$spec] = $file
    }
    return $files[$spec]
}

try {
    $results = foreach ($request in $requests) {
        $at = $request.at ?? 'head'
        $check = $request.check
        if ($check -ceq 'Read-ResourceValues') {
            if ($request.keys -isnot [array] -or $request.keys.Count -notin (1..128) -or
                @($request.keys | Where-Object { $_ -isnot [string] -or [string]::IsNullOrWhiteSpace($_) }).Count) {
                throw 'Expected an array of 1 to 128 non-blank resource keys.'
            }
            $entries = (Read-LocalizationFile (Get-Snapshot ([string]$request.file) $at)).Entries
            [ordered]@{
                input = $request
                values = @(foreach ($key in $request.keys) {
                    @{ key = $key; entry = $entries[$key] }
                })
            }
            continue
        }
        $arguments = if ($check -cin @('Test-ResourceSyntax', 'Test-ResourceEncoding')) {
            @{ File = Get-Snapshot ([string]$request.file) $at }
        } elseif ($check -cin @('Test-RequiredKeys', 'Test-PlaceholderParity', 'Test-LockedContent', 'Test-PseudoLocale')) {
            @{
                SourceFile = Get-Snapshot ([string]$request.sourceFile) $at
                TargetFile = Get-Snapshot ([string]$request.targetFile) $at
            }
        } else {
            throw 'Unknown localization check.'
        }
        if ($request.Contains('originalAt') -and $check -ceq 'Test-ResourceEncoding') {
            $arguments.OriginalFile = Get-Snapshot ([string]$request.file) ([string]$request.originalAt)
        }
        if ($request.Contains('keys') -and $arguments.ContainsKey('SourceFile')) {
            if ($request.keys -isnot [array] -or !$request.keys.Count -or
                @($request.keys | Where-Object { $_ -isnot [string] }).Count) {
                throw 'Expected a non-empty array of resource keys.'
            }
            $arguments.Keys = [string[]]$request.keys
        }
        if ($request.Contains('locale') -and $check -cin @('Test-LockedContent', 'Test-PseudoLocale')) {
            $arguments.Locale = [string]$request.locale
        }

        $result = & $check @arguments
        $findings = @($result.results | Where-Object status -cne 'PASS')
        # Snapshot storage names are not evidence. Preserve checked paths in the request.
        [ordered]@{
            input = $request
            status = $result.status
            findings = @($findings | Select-Object @{ Name = 'key'; Expression = { $_.resource } }, status, message)
        }
    }
    ConvertTo-Json -InputObject @($results) -Depth 10 -Compress
} finally {
    Remove-Item -LiteralPath $root.FullName -Recurse -Force
}
