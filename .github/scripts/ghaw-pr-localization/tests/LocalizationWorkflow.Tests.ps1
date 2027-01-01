# Copyright (c) Microsoft Corporation.
# Licensed under the MIT license.

Describe 'Unified gh-aw v1.4.8 Localization workflow contract' {
    BeforeAll {
        $script:repoRoot = (Resolve-Path (Join-Path $PSScriptRoot '../../../..')).Path
        $script:controller = Get-Content -LiteralPath (Join-Path $script:repoRoot '.github/workflows/ghaw-pr-localization-controller.yml') -Raw
        $script:workflow = Get-Content -LiteralPath (Join-Path $script:repoRoot '.github/workflows/ghaw-pr-localization.md') -Raw
        $script:lock = Get-Content -LiteralPath (Join-Path $script:repoRoot '.github/workflows/ghaw-pr-localization.lock.yml') -Raw
    }

    It 'uses a minimal workflow_call controller without workflow_dispatch or polling' {
        $script:controller | Should -Match "uses: \./\.github/workflows/ghaw-pr-localization\.lock\.yml"
        $script:controller | Should -Match "GH_AW_DEFAULT_OTLP_ENDPOINT"
        $script:controller | Should -Match "GH_AW_DEFAULT_OTLP_HEADERS"
        $script:controller | Should -Match "id-token:\s*write"
        $script:controller | Should -Not -Match "createWorkflowDispatch|workflow_dispatch"
    }

    It 'pre-stages deterministic localization checks, patches, and snapshots on a read-only mount without mcp-scripts' {
        $script:workflow | Should -Match "localization-review:/tmp/gh-aw/localization-review:ro"
        $script:workflow | Should -Match "verify-localization\.ps1"
        $script:workflow | Should -Match "deterministic-checks\.json"
        $script:workflow | Should -Match "review\.patch"
        $script:workflow | Should -Match "comparison\.patch"
        $script:workflow | Should -Not -Match "mcp-scripts"
        $script:lock | Should -Not -Match "mcpscripts"
        $script:lock | Should -Not -Match "issues:\s*write"
    }

    It 'binds the reusable role as read-only mount text and gates publication on detection' {
        $script:workflow | Should -Match 'git show "\$WORKFLOW_SHA:\.github/agents/localization\.agent\.md" > "\$evidence/ROLE\.md"'
        $script:workflow | Should -Match "publish_localization_review"
        $script:workflow | Should -Match "require_localization_publication"
        $script:lock | Should -Match "needs\.detection\.outputs\.detection_success == 'true'"
    }

    It 'writes deterministic JSON results when verify-localization.ps1 runs with -OutputJson' {
        $tempDir = Join-Path ([IO.Path]::GetTempPath()) ("l10n-json-test-" + [guid]::NewGuid())
        New-Item -ItemType Directory -Path $tempDir -Force | Out-Null
        try {
            Push-Location $tempDir
            git init --quiet --initial-branch=main
            git config user.name "Test"
            git config user.email "test@example.invalid"
            New-Item -ItemType Directory -Path "tools/wta/locales" -Force | Out-Null
            Set-Content -LiteralPath "tools/wta/locales/en-US.yml" -Value "hello: `"Hello {0}`"`n" -NoNewline
            Set-Content -LiteralPath "tools/wta/locales/fr-FR.yml" -Value "hello: `"Bonjour {0}`"`n" -NoNewline
            git add .
            git commit --quiet -m "base"
            $base = (git rev-parse HEAD).Trim()

            Set-Content -LiteralPath "tools/wta/locales/en-US.yml" -Value "hello: `"Hello {0}!`"`n" -NoNewline
            Set-Content -LiteralPath "tools/wta/locales/fr-FR.yml" -Value "hello: `"Bonjour {0}!`"`n" -NoNewline
            git add .
            git commit --quiet -m "head"
            $head = (git rev-parse HEAD).Trim()

            $jsonPath = Join-Path $tempDir "deterministic-checks.json"
            $snapDir = Join-Path $tempDir "snaps"
            & (Join-Path $script:repoRoot '.github/scripts/ghaw-pr-localization/verify-localization.ps1') `
                -ComparisonBase $base -ExpectedHead $head -SnapshotDirectory $snapDir -OutputJson $jsonPath
            $LASTEXITCODE | Should -Be 0
            Test-Path -LiteralPath $jsonPath | Should -BeTrue
            $parsed = Get-Content -LiteralPath $jsonPath -Raw | ConvertFrom-Json
            $parsed.status | Should -Be 'PASS'
            $parsed.comparisonBase | Should -Be $base
            $parsed.expectedHead | Should -Be $head
            @($parsed.changedPaths).Count | Should -Be 2
        } finally {
            Pop-Location
            Remove-Item -LiteralPath $tempDir -Recurse -Force -ErrorAction SilentlyContinue
        }
    }
}