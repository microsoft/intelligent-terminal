# Copyright (c) Microsoft Corporation.
# Licensed under the MIT license.

Describe 'Localization shared summary template and native publication' {
    BeforeAll {
        $script:repoRoot = (Resolve-Path (Join-Path $PSScriptRoot '../../../..')).Path
        $script:template = Get-Content -LiteralPath (Join-Path $script:repoRoot '.github/workflows/shared/localization-summary.md') -Raw
        $script:workflow = Get-Content -LiteralPath (Join-Path $script:repoRoot '.github/workflows/ghaw-pr-localization.md') -Raw
        $script:publisher = Get-Content -LiteralPath (Join-Path $script:repoRoot '.github/scripts/ghaw-pr-localization/publish-localization-review.mjs') -Raw
    }

    It 'uses one shared template without mcp-scripts and routes through publish_localization_review' {
        $script:template | Should -Not -Match 'mcp-scripts|submit-localization-report'
        $script:template | Should -Match 'publish_localization_review'
        $script:template | Should -Match '## Localization · Review'
        $script:workflow | Should -Match 'shared/localization-summary\.md'
    }

    It 'enforces single native completion, bounded Markdown, and snapshot verification in publisher' {
        $script:publisher | Should -Match "publish_localization_review"
        $script:publisher | Should -Match "65536"
        $script:publisher | Should -Match "verifySnapshot"
        $script:publisher | Should -Match "publishReviewThreads"
    }
}