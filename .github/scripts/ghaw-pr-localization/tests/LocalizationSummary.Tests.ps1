#Requires -Modules @{ ModuleName='Pester'; ModuleVersion='5.0.0' }

Describe 'Agent-authored localization summary publication' -Tag 'Unit' {
    BeforeAll {
        $script:controllerPath = Join-Path $PSScriptRoot '..\..\..\workflows\ghaw-pr-localization-controller.yml'
        $script:summaryTemplatePath = Join-Path $PSScriptRoot '..\..\..\workflows\shared\localization-summary.md'
        $script:workerPath = Join-Path $PSScriptRoot '..\..\..\workflows\ghaw-pr-localization.md'

        function Invoke-SummaryPublication {
            param(
                [Parameter(Mandatory)][AllowEmptyString()][string]$Content,
                [switch]$CompletionCheck,
                [switch]$Missing,
                [switch]$Stale
            )

            $caseRoot = Join-Path $TestDrive ([guid]::NewGuid().ToString('N'))
            $summaryRoot = Join-Path $caseRoot 'localization-summary'
            [IO.Directory]::CreateDirectory($summaryRoot) | Out-Null
            $encoding = [Text.UTF8Encoding]::new($false)
            if (-not $Missing) {
                [IO.File]::WriteAllText((Join-Path $summaryRoot 'localization-summary.md'), $Content, $encoding)
                $artifactHead = if ($Stale) { 'b' * 40 } else { 'a' * 40 }
                [IO.File]::WriteAllText((Join-Path $summaryRoot 'review-head.txt'), $artifactHead, $encoding)
            }
            $publishedPath = Join-Path $caseRoot 'published.md'
            $capturedCheck = Join-Path $caseRoot 'check.json'
            $stepName = if ($CompletionCheck) { 'Publish localization check on the PR head' } else { 'Publish agent-authored localization summary' }
            $controller = Get-Content -LiteralPath $script:controllerPath -Raw
            $match = [regex]::Match(
                $controller,
                "(?ms)^      - name: $stepName\r?\n.*?^          script: \|\r?\n(?<script>.*?)(?=^      - name:|\z)"
            )
            if (-not $match.Success) { throw "Cannot find summary publication step: $stepName" }
            $body = $match.Groups['script'].Value -replace '(?m)^            ', ''
            $bodyLiteral = ConvertTo-Json -InputObject $body -Compress
            $captureLiteral = ConvertTo-Json -InputObject $capturedCheck -Compress
            $nodeScript = @"
const fs = require('fs');
const run = new (Object.getPrototypeOf(async function() {}).constructor)('require', 'github', 'context', $bodyLiteral);
const github = { rest: {
  pulls: { get: async () => ({ data: { state: 'open', head: { sha: 'a'.repeat(40) }, base: { sha: 'b'.repeat(40) } } }) },
  checks: { create: async check => fs.writeFileSync($captureLiteral, JSON.stringify(check)) }
} };
const context = { repo: { owner: 'test', repo: 'repo' }, payload: {}, runId: 1 };
run(require, github, context).catch(error => { console.error(error.message); process.exitCode = 1; });
"@
            $nodePath = Join-Path $caseRoot 'publish.js'
            [IO.File]::WriteAllText($nodePath, $nodeScript, $encoding)
            $names = @('RUNNER_TEMP', 'GITHUB_STEP_SUMMARY', 'CONTROLLER_RUN_URL', 'GITHUB_RUN_ATTEMPT',
                'REVIEW_MODE', 'ADMITTED_PULL', 'REVIEW_STATUS', 'WORKER_CONCLUSION', 'SNAPSHOT_OUTCOME',
                'SNAPSHOT_STATUS', 'CHECKPOINT_ID')
            $original = @{}
            foreach ($name in $names) { $original[$name] = [Environment]::GetEnvironmentVariable($name) }
            try {
                $env:RUNNER_TEMP = $caseRoot
                $env:GITHUB_STEP_SUMMARY = $publishedPath
                $env:REVIEW_MODE = 'full'
                $env:ADMITTED_PULL = @{ number = 1; head = @{ sha = 'a' * 40 }; base = @{ sha = 'b' * 40 } } | ConvertTo-Json -Compress
                $env:REVIEW_STATUS = 'success'
                $env:WORKER_CONCLUSION = 'success'
                $env:SNAPSHOT_OUTCOME = 'success'
                $env:SNAPSHOT_STATUS = 'FIXABLE'
                $env:CHECKPOINT_ID = '123'
                $env:GITHUB_RUN_ATTEMPT = '2'
                $env:CONTROLLER_RUN_URL = 'https://github.com/test/repo/actions/runs/1'
                $output = & node $nodePath 2>&1
                $exitCode = $LASTEXITCODE
            } finally {
                foreach ($name in $names) { [Environment]::SetEnvironmentVariable($name, $original[$name]) }
            }
            $published = if (Test-Path -LiteralPath $publishedPath) { [IO.File]::ReadAllText($publishedPath) } else { $null }
            $check = if (Test-Path -LiteralPath $capturedCheck) { Get-Content -LiteralPath $capturedCheck -Raw | ConvertFrom-Json } else { $null }
            return [pscustomobject]@{ ExitCode = $exitCode; Output = ($output | Out-String); Published = $published; Check = $check }
        }
    }

    It 'copies completed actionable reports unchanged into Actions and the PR check' {
        $content = @'
## Localization · Review

**⚠️ Action needed: 1 medium finding**

Coverage: Delta — changed WTA keys.

<details>
<summary>Localization evidence</summary>

`${literal}` & <not a script>

</details>
'@
        $published = Invoke-SummaryPublication -Content $content
        $published.ExitCode | Should -Be 0
        $published.Published | Should -BeExactly $content

        $completion = Invoke-SummaryPublication -Content $content -CompletionCheck
        $completion.ExitCode | Should -Be 0
        $completion.Check.output.summary | Should -BeExactly $content
        $completion.Check.conclusion | Should -Be 'success'
        $completion.Check.external_id | Should -Be 'ensure-localization:v1:1:2:complete'
    }

    It 'fails explicitly when the Markdown artifact is missing, empty, or oversized' {
        $missing = Invoke-SummaryPublication -Content '' -Missing
        $missing.ExitCode | Should -Be 1
        $missing.Published | Should -BeNullOrEmpty
        $stale = Invoke-SummaryPublication -Content 'Completed report' -Stale
        $stale.ExitCode | Should -Be 1
        $stale.Output | Should -Match 'different head'
        foreach ($content in @('', ('x' * (64 * 1024 + 1)))) {
            $result = Invoke-SummaryPublication -Content $content
            $result.ExitCode | Should -Be 1
            $result.Output | Should -Match 'non-empty regular Markdown file'
            $result.Published | Should -BeNullOrEmpty
        }

    }

    It 'requires a single native completion receipt and preserves blocked drafts as diagnostic artifacts' {
        $controller = Get-Content -LiteralPath $script:controllerPath -Raw
        $controller | Should -Match "(?s)name: Download agent-authored localization summary\s+if: steps\.worker\.outputs\.conclusion == 'success'"
        $controller | Should -Match "(?s)name: Publish agent-authored localization summary\s+if: steps\.worker\.outputs\.conclusion == 'success'\s+uses:"
        $template = Get-Content -LiteralPath $script:summaryTemplatePath -Raw
        $template | Should -Match 'name: Upload incomplete localization draft for diagnostics\s+if: always\(\)'
        $controller | Should -Match '(?s)name: Enforce internal worker success\s+if: always\(\)'
        $worker = Get-Content -LiteralPath $script:workerPath -Raw
        $match = [regex]::Match($worker, '(?ms)name: Require complete localization report before publication.*?^          run: \|\r?\n(?<body>.*?)(?=^        - name:)')
        $receiptPath = Join-Path $TestDrive 'agent_output.json'
        $match.Success | Should -BeTrue
        $gate = [scriptblock]::Create(($match.Groups['body'].Value -replace '(?m)^            ', '').
            Replace('$env:GH_AW_AGENT_OUTPUT', "'$receiptPath'").
            Replace('$env:RUNNER_TEMP', "'$TestDrive'").
            Replace('$env:EXPECTED_HEAD_SHA', "'checked-head'"))
        Set-Content -LiteralPath $receiptPath -Value '{"items":[{"type":"deliver_localization_report","markdown":"## Localization · Review"}]}'
        { & $gate } | Should -Not -Throw
        Get-Content -LiteralPath (Join-Path $TestDrive 'localization-report/review-head.txt') -Raw | Should -BeExactly 'checked-head'
        foreach ($invalid in @(
            '{"items":[{"type":"report_incomplete"}]}'
            '{"items":[{"type":"push_to_pull_request_branch"}]}'
            '{"items":[{"type":"noop"}]}'
            '{"items":[{"type":"deliver_localization_report"},{"type":"noop"}]}'
            '{"items":[{"type":"deliver_localization_report"}],"errors":["invalid outcome"]}'
        )) {
            Set-Content -LiteralPath $receiptPath -Value $invalid
            { & $gate } | Should -Throw '*Localization did not complete*'
        }
    }

    It 'uses one shared Copilot template instead of composing summaries in scripts' {
        $controller = Get-Content -LiteralPath $script:controllerPath -Raw
        $template = Get-Content -LiteralPath $script:summaryTemplatePath -Raw
        $controller | Should -Not -Match 'const summary = \[|Add-Content.*GITHUB_STEP_SUMMARY|echo.*>>.*GITHUB_STEP_SUMMARY|Report AI usage'
        $controller | Should -Match 'name: localization-summary-\$\{\{ steps\.worker\.outputs\.run_attempt \}\}'
        $template | Should -Match 'author[\s\S]*localization-summary\.md'
        $template | Should -Match 'Do not generate the prose with\s+a script'
        $template | Should -Match 'if-no-files-found: ignore'
        $template | Should -Not -Match '## Localization · Repair'
        $template | Should -Match '(?s)```markdown\s+## Localization · Review\s+\*\*[^*]+\*\*\s+Coverage: <Full or Delta>.*?<details>.*?### Scope and findings.*?### Limitations.*?</details>\s+```'
        $template | Should -Match '### Verification'
    }
}
