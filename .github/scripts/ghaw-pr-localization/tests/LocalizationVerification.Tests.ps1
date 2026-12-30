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
        function Get-Inventory {
            $json = & pwsh -NoProfile -NonInteractive -File $verifier `
                -ComparisonBase $base -ExpectedHead $head -SnapshotDirectory $snapshots -Inventory
            $LASTEXITCODE | Should -Be 0
            $json | ConvertFrom-Json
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

    It 'counts changed and deleted English keys across untouched and removed tracked locales' {
        $extra = 'tools/wta/locales/ja-JP.yml'
        'Label: "Old {0}"' | Set-Content $extra
        $base = Save-Commit 'Extra tracked counterpart'
        'Label: "New {0}"', 'Added: "New"' | Set-Content $source
        Remove-Item -LiteralPath $extra
        $head = Save-Commit 'Change source and remove a counterpart'
        $receipt = Get-Inventory
        $receipt.status | Should -Be 'complete'
        $receipt.counts.changedKeys | Should -Be 2
        $receipt.counts.deletedKeys | Should -Be 1
        $receipt.counts.affectedTrackedTargets | Should -Be 2
        $receipt.counts.affectedTrackedLocales | Should -Be 2
        $family = $receipt.families[0]
        $family.changedKeys | Should -Be @('Added', 'Label')
        $family.deletedKeys | Should -Be @('Debt')
        $family.targets.path | Should -Be @($target, $extra)
        $family.targets[0].head | Should -BeTrue
        $family.targets[1].head | Should -BeFalse
    }

    It 'reports historical keys after an English RESW authority is removed' {
        $root = 'src/cascadia/Test/Resources'
        $null = New-Item -ItemType Directory -Path "$root/de-DE"
        $xml = '<root><data name="Hello"><value>Welcome</value></data></root>'
        $xml | Set-Content "$root/Resource.resw"
        $xml | Set-Content "$root/de-DE/Resource.resw"
        $base = Save-Commit 'Neutral resource authority and tracked counterpart'
        Remove-Item -LiteralPath "$root/Resource.resw"
        $head = Save-Commit 'Remove resource authority'
        $receipt = Get-Inventory
        $family = $receipt.families[0]
        $family.baseAuthority | Should -Be "$root/Resource.resw"
        $family.headAuthority | Should -BeNullOrEmpty
        $family.deletedKeys | Should -Be @('Hello')
        $family.targets[0].path | Should -Be "$root/de-DE/Resource.resw"
    }

    It 'distinguishes no-op, target-only and unsupported resource snapshots' {
        $head = $base
        (Get-Inventory).status | Should -Be 'skipped-no-resources'
        'Label: "Nouveau {0}"' | Set-Content $target
        $head = Save-Commit 'Adjust locale only'
        $receipt = Get-Inventory
        $receipt.families[0].status | Should -Be 'skipped-target-only'
        $receipt.families[0].changedTargetPaths | Should -Be @($target)
        $receipt.counts.changedKeys | Should -Be 0
        'Label: [not, a, scalar]' | Set-Content $source
        'Label: "unsupported extension"' | Set-Content 'tools/wta/locales/test.yaml'
        $head = Save-Commit 'Unsupported authority shape and path'
        $receipt = Get-Inventory
        $receipt.status | Should -Be 'partial'
        $receipt.families[0].status | Should -Be 'unsupported-authority-snapshot'
        $receipt.unsupported[0].path | Should -Be 'tools/wta/locales/test.yaml'
    }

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
  {"check":"Test-PlaceholderParity","sourceFile":"tools/wta/locales/en-US.yml","targetFile":"tools/wta/locales/fr-FR.yml","keys":["Label","Debt"]},
  {"check":"Test-PlaceholderParity","sourceFile":"tools/wta/locales/en-US.yml","targetFile":"tools/wta/locales/fr-FR.yml","keys":["Label"],"at":"review-base"}
]
'@
        $result.ExitCode | Should -Be 0 -Because $result.Log
        $checks = $result.Log | ConvertFrom-Json
        $checks[0].status | Should -Be 'FIXABLE'
        ($checks[0].findings.key | Sort-Object) | Should -Be @('Debt', 'Label')
        $checks[1].status | Should -Be 'PASS'
        $checks[1].findings.Count | Should -Be 0
    }

    It 'rejects checker requests for paths outside localization resources' {
        $head = $base
        $result = Invoke-ScopedChecks '[{"check":"Test-ResourceSyntax","file":"tools/wta/locales/../Cargo.toml"}]'
        $result.ExitCode | Should -Not -Be 0
        $result.Log | Should -Match 'Expected a localization resource path'
    }

    It 'reads only selected candidate and historical values from a trusted checkout' {
        'Label: "Nouveau {0}"', 'Unrequested: "Autre"' | Set-Content $target
        $head = Save-Commit 'Candidate values'
        git switch -q --detach $base
        $result = Invoke-ScopedChecks @'
[
  {"check":"Read-ResourceValues","file":"tools/wta/locales/fr-FR.yml","keys":["Label","Missing"]},
  {"check":"Read-ResourceValues","file":"tools/wta/locales/fr-FR.yml","keys":["Label"],"at":"comparison-base"}
]
'@
        $result.ExitCode | Should -Be 0 -Because $result.Log
        $values = $result.Log | ConvertFrom-Json
        $values[0].values.Count | Should -Be 2
        $values[0].values[0].entry.Value | Should -BeExactly 'Nouveau {0}'
        $values[0].values[1].entry | Should -BeNullOrEmpty
        $values[1].values[0].entry.Value | Should -Not -Be 'Nouveau {0}'
        $result.Log | Should -Not -Match 'Unrequested|Autre'
        git rev-parse HEAD | Should -BeExactly $base
        git status --porcelain | Should -BeNullOrEmpty
    }

    It 'rejects an unscoped value read' {
        $head = $base
        $result = Invoke-ScopedChecks '[{"check":"Read-ResourceValues","file":"tools/wta/locales/fr-FR.yml"}]'
        $result.ExitCode | Should -Not -Be 0
        $result.Log | Should -Match 'non-blank resource keys'
    }
}
