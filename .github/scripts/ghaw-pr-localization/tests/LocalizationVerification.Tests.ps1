#Requires -Modules @{ ModuleName='Pester'; ModuleVersion='5.0.0' }

Describe 'Read-only localization snapshot checks' -Tag 'Unit' {
    BeforeAll {
        $verifier = Join-Path $PSScriptRoot '../verify-localization.ps1'
        function Save-Commit([string]$Message) {
            git add --all
            git -c user.email=test@example.com -c user.name=Test -c commit.gpgsign=false commit -qm $Message
            if ($LASTEXITCODE) { throw 'Fixture commit failed.' }
            git rev-parse HEAD
        }
        function Invoke-Verification {
            $log = & pwsh -NoProfile -NonInteractive -File $verifier `
                -ComparisonBase $base -ExpectedHead $head -SnapshotDirectory $snapshots 2>&1
            @{ ExitCode = $LASTEXITCODE; Log = $log -join "`n" }
        }

        function Invoke-ScopedChecks([string]$Requests) {
            $toolRoot = New-Item -ItemType Directory -Force -Path "$repo-tool"
            Copy-Item (Join-Path $PSScriptRoot '../Invoke-LocalizationReviewChecks.ps1') $toolRoot
            Copy-Item (Join-Path $PSScriptRoot '../../../skills/ensure-localization/scripts/localization_checks.ps1') $toolRoot
            $vars = @{
                GITHUB_WORKSPACE = $repo; RUNNER_TEMP = $toolRoot.FullName; LOCALIZATION_HEAD = $head
                LOCALIZATION_REVIEW_BASE = $base; LOCALIZATION_COMPARISON_BASE = $base
            }
            $original = @{}
            try {
                foreach ($name in $vars.Keys) {
                    $original[$name] = [Environment]::GetEnvironmentVariable($name)
                    [Environment]::SetEnvironmentVariable($name, $vars[$name])
                }
                $log = $Requests | & pwsh -NoProfile -NonInteractive -File (Join-Path $toolRoot 'Invoke-LocalizationReviewChecks.ps1') 2>&1
                @{ ExitCode = $LASTEXITCODE; Log = $log -join "`n" }
            } finally {
                foreach ($name in $original.Keys) { [Environment]::SetEnvironmentVariable($name, $original[$name]) }
            }
        }
    }

    BeforeEach {
        $repo = Join-Path $TestDrive ([guid]::NewGuid().ToString('N'))
        $snapshots = "$repo-snapshots"
        $null = New-Item -ItemType Directory -Path "$repo/tools/wta/locales"
        Push-Location $repo
        git init -q
        $source = 'tools/wta/locales/en-US.yml'
        $target = 'tools/wta/locales/fr-FR.yml'
        'Label: "Old {0}"', 'Debt: "Unchanged {0}"' | Set-Content $source
        'Label: "Ancien {0}"', 'Debt: "Ancien"' | Set-Content $target
        $base = Save-Commit 'Baseline with unrelated placeholder debt'
    }
    AfterEach { Pop-Location }

    It 'passes a valid committed change without expanding to unrelated key debt' {
        'Label: "Nouveau {0}"', 'Debt: "Ancien"' | Set-Content $target
        $head = Save-Commit 'Valid localization'
        $result = Invoke-Verification
        $result.ExitCode | Should -Be 0 -Because $result.Log
        $result.Log | Should -Match 'snapshot checks PASS'
    }

    It 'reports immutable placeholder debt even if the working copy was repaired' {
        'Label: "Nouveau"', 'Debt: "Ancien"' | Set-Content $target
        $head = Save-Commit 'Broken placeholder'
        'Label: "Nouveau {0}"', 'Debt: "Ancien"' | Set-Content $target
        $result = Invoke-Verification
        $result.ExitCode | Should -Be 0 -Because $result.Log
        $result.Log | Should -Match 'Test-PlaceholderParity'
        $result.Log | Should -Match 'snapshot checks FIXABLE'
        (Get-Content $target -Raw) | Should -Match 'Nouveau \{0\}'
    }

    It 'checks canonically equivalent spellings as distinct resource IDs and lock tokens' {
        $composed = [string][char]0xE9
        $decomposed = "e$([char]0x301)"
        $sourceDir = 'src/cascadia/Test/Resources/en-US'
        $targetDir = 'src/cascadia/Test/Resources/fr-FR'
        $null = New-Item -ItemType Directory -Path $sourceDir, $targetDir
        $xml = '<root><data name="{0}"><value>{1}</value></data><data name="{2}"><value>{3}</value><comment>{{Locked="{4}"}}</comment></data></root>'
        $xml -f $composed, 'One', $decomposed, "Two $composed", $composed |
            Set-Content "$sourceDir/$composed.resw" -Encoding utf8BOM
        $xml -f $composed, 'Un', $decomposed, "Deux $composed", $composed |
            Set-Content "$targetDir/$composed.resw" -Encoding utf8BOM
        $base = Save-Commit 'Distinct resource IDs and original token'
        $xml -f $composed, 'Premier', $decomposed, "Deux $decomposed", $composed |
            Set-Content "$targetDir/$composed.resw" -Encoding utf8BOM
        $head = Save-Commit 'Change the literal spelling of the locked token'
        $result = Invoke-Verification
        $result.ExitCode | Should -Be 0 -Because $result.Log
        $result.Log | Should -Match 'Test-LockedContent'
        $result.Log | Should -Match 'snapshot checks FIXABLE'
    }

    It 'reports missing locale keys without blocking comparison of keys present in both files' {
        'Label: "New {0}"', 'Debt: "Unchanged {0}"', 'New: "New {1}"' | Set-Content $source
        'Label: "Nouveau"', 'Debt: "Ancien"' | Set-Content $target
        $head = Save-Commit 'Source added a missing key and target broke a placeholder'
        $result = Invoke-Verification
        $result.ExitCode | Should -Be 0 -Because $result.Log
        $result.Log | Should -Match 'Test-RequiredKeys'
        $result.Log | Should -Match 'Test-PlaceholderParity'
        $result.Log | Should -Match 'snapshot checks FIXABLE'
    }

    It 'reports <Check> failures on the immutable head' -ForEach @(
        @{ Check = 'Test-RequiredKeys'; Content = @('Debt: "Ancien"') }
        @{ Check = 'Test-ResourceSyntax'; Content = @('Label: [not, a, scalar]', 'Debt: "Ancien"') }
        @{ Check = 'Test-ResourceEncoding'; Content = @('Label: "Nouveau {0}"', 'Debt: "Ancien"') }
        @{ Check = 'Test-LockedContent'; Content = @('Label: "Nouveau {0}"', 'Debt: "Ancien"') }
        @{ Check = 'Test-PseudoLocale'; Content = @('Label: "Old {0}"', 'Debt: "Unchanged {0}"') }
    ) {
        switch ($Check) {
            'Test-ResourceEncoding' { $Content | Set-Content $target -Encoding utf8BOM }
            'Test-LockedContent' {
                'Label: "Old {0}" # {Locked}', 'Debt: "Unchanged {0}"' | Set-Content $source
                $Content | Set-Content $target
            }
            'Test-PseudoLocale' { $Content | Set-Content 'tools/wta/locales/qps-ploc.yml' }
            default { $Content | Set-Content $target }
        }
        $head = Save-Commit 'Invalid resource'
        $result = Invoke-Verification
        $result.Log | Should -Match $Check
        if ($Check -eq 'Test-ResourceSyntax') {
            $result.ExitCode | Should -Not -Be 0
        } else {
            $result.ExitCode | Should -Be 0 -Because $result.Log
            $result.Log | Should -Match 'snapshot checks FIXABLE'
        }
    }

    It 'distinguishes paired file removals from missing targets' {
        Remove-Item -LiteralPath $target
        $head = Save-Commit 'Removed target only'
        $result = Invoke-Verification
        $result.ExitCode | Should -Be 0 -Because $result.Log
        $result.Log | Should -Match 'FIXABLE: Missing localized target'

        Remove-Item -LiteralPath $source
        $head = Save-Commit 'Removed source too'
        $result = Invoke-Verification
        $result.ExitCode | Should -Be 0 -Because $result.Log
        $result.Log | Should -Match 'snapshot checks PASS'
    }

    It 'runs batched scoped checks on immutable current and historical blobs' {
        'Label: "Nouveau"', 'Debt: "Ancien"' | Set-Content $target
        $head = Save-Commit 'Invalid placeholder at head'
        'Label: "Nouveau {0}"', 'Debt: "Ancien"' | Set-Content $target
        $result = Invoke-ScopedChecks @'
[
  {"check":"Test-PlaceholderParity","sourceFile":"tools/wta/locales/en-US.yml","targetFile":"tools/wta/locales/fr-FR.yml","keys":["Label"]},
  {"check":"Test-PlaceholderParity","sourceFile":"tools/wta/locales/en-US.yml","targetFile":"tools/wta/locales/fr-FR.yml","keys":["Label"],"at":"review-base"}
]
'@
        $result.ExitCode | Should -Be 0 -Because $result.Log
        $checks = $result.Log | ConvertFrom-Json
        $checks[0].status | Should -Be 'FIXABLE'
        $checks[1].status | Should -Be 'PASS'
    }

    It 'rejects checker requests for paths outside localization resources' {
        $head = $base
        $result = Invoke-ScopedChecks '[{"check":"Test-ResourceSyntax","file":"tools/wta/locales/../Cargo.toml"}]'
        $result.ExitCode | Should -Not -Be 0
        $result.Log | Should -Match 'Expected a localization resource path'
    }
}
