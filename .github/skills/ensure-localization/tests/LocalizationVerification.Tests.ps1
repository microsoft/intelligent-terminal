#Requires -Modules @{ ModuleName='Pester'; ModuleVersion='5.0.0' }

Describe 'Native localization publication verification' -Tag 'Unit' {
    BeforeAll {
        $verifier = Join-Path $PSScriptRoot '../scripts/verify-localization.ps1'
        function Save-Commit([string]$Message) {
            git add --all
            git -c user.email=test@example.com -c user.name=Test -c commit.gpgsign=false commit -qm $Message
            if ($LASTEXITCODE) { throw 'Fixture commit failed.' }
            git rev-parse HEAD
        }
        function Invoke-Verification([string]$Outcome = 'noop') {
            @{ items = @(@{ type = $Outcome; branch = 'fixture' }) } | ConvertTo-Json |
                Set-Content -LiteralPath (Join-Path $outputDir 'agent_output.json')
            $log = & pwsh -NoProfile -NonInteractive -File $verifier -ComparisonBase $base -ExpectedHead $head -OutputDirectory $outputDir 2>&1
            @{ ExitCode = $LASTEXITCODE; Log = $log -join "`n" }
        }
        function Save-Patch {
            $null = Save-Commit 'Repair [localization-expert]'
            $patch = git format-patch -1 -o $outputDir
            $content = [IO.File]::ReadAllText($patch)
            $headerEnd = $content.IndexOf("`n") + 1
            [IO.File]::WriteAllText((Join-Path $outputDir 'aw-fixture.patch'),
                $content.Insert($headerEnd, "X-GH-AW-Base-Commit: $head`n"))
            Remove-Item -LiteralPath $patch
        }
    }

    BeforeEach {
        $repo = Join-Path $TestDrive ([guid]::NewGuid().ToString('N'))
        $outputDir = "$repo-out"
        $null = New-Item -ItemType Directory -Path "$repo/tools/wta/locales", "$outputDir/agent"
        Push-Location $repo
        git init -q
        $source = 'tools/wta/locales/en-US.yml'
        $target = 'tools/wta/locales/fr-FR.yml'
        'Label: "Old {0}"', 'Debt: "Unchanged {0}"' | Set-Content $source
        'Label: "Ancien {0}"', 'Debt: "Ancien"' | Set-Content $target
        $base = Save-Commit 'Baseline with unrelated placeholder debt'
        '**Final checks:** PASS', '**Independent review:** PASS' |
            Set-Content (Join-Path $outputDir 'agent/localization-summary.md')
    }
    AfterEach { Pop-Location }

    It 'passes a valid committed change without expanding to unrelated key debt' {
        'Label: "Nouveau {0}"', 'Debt: "Ancien"' | Set-Content $target
        $head = Save-Commit 'Valid localization'
        $result = Invoke-Verification
        $result.ExitCode | Should -Be 0 -Because $result.Log
        $result.Log | Should -Match 'verification PASS'
    }

    It 'rejects a broken immutable target even if Markdown says PASS and the working copy was repaired' {
        'Label: "Nouveau"', 'Debt: "Ancien"' | Set-Content $target
        $head = Save-Commit 'Broken placeholder'
        'Label: "Nouveau {0}"', 'Debt: "Ancien"' | Set-Content $target
        $result = Invoke-Verification
        $result.ExitCode | Should -Not -Be 0
        $result.Log | Should -Match 'Test-PlaceholderParity did not pass'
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
        $result.ExitCode | Should -Not -Be 0
        $result.Log | Should -Match 'Test-LockedContent did not pass'
    }

    It 'validates the native patch rather than current workspace or just original PR files' {
        'Label: "New {0}"', 'Debt: "Unchanged {0}"', 'New: "New {1}"' | Set-Content $source
        $head = Save-Commit 'Source added a key'
        'Label: "Nouveau {0}"', 'Debt: "Ancien"', 'New: "Nouveau {1}"' | Set-Content $target
        Save-Patch
        'Label: "Different working copy"' | Set-Content $target
        $result = Invoke-Verification 'push_to_pull_request_branch'
        $result.ExitCode | Should -Be 0 -Because $result.Log
        (Get-Content $target -Raw) | Should -Match 'Different working copy'
        $patchPath = Join-Path $outputDir 'aw-fixture.patch'
        $patch = [IO.File]::ReadAllText($patchPath)
        [IO.File]::WriteAllText($patchPath, $patch.Replace("X-GH-AW-Base-Commit: $head", "X-GH-AW-Base-Commit: $base"))
        (Invoke-Verification 'push_to_pull_request_branch').Log | Should -Match 'must record the expected PR head'
        Copy-Item "$outputDir/aw-fixture.patch" "$outputDir/aw-extra.patch"
        (Invoke-Verification 'push_to_pull_request_branch').Log | Should -Match 'Expected exactly one native patch'
    }

    It 'blocks <Check> failures on the candidate files' -ForEach @(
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
        $result.ExitCode | Should -Not -Be 0
        $result.Log | Should -Match "$Check did not pass"
    }

    It 'rejects incomplete native output and a push with no patch' {
        'Label: "Nouveau {0}"', 'Debt: "Ancien"' | Set-Content $target
        $head = Save-Commit 'Changed target'
        (Invoke-Verification 'report_incomplete').Log | Should -Match 'Localization did not complete'
        (Invoke-Verification 'push_to_pull_request_branch').Log | Should -Match 'Expected exactly one native patch'
    }
}
