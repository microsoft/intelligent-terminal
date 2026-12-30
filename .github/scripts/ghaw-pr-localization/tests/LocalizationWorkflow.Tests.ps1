#Requires -Modules @{ ModuleName='Pester'; ModuleVersion='5.0.0' }

Describe 'Localization workflow contracts' -Tag 'Unit' {
    BeforeAll {
        $script:workflowRoot = Join-Path $PSScriptRoot '..\..\..\workflows'
        $script:repairPath = Join-Path $script:workflowRoot 'ghaw-pr-localization.md'
        $script:controllerPath = Join-Path $script:workflowRoot 'ghaw-pr-localization-controller.yml'
        $script:lockPath = Join-Path $script:workflowRoot 'ghaw-pr-localization.lock.yml'

        function Invoke-WorkerFreshnessCheck {
            param(
                [Parameter(Mandatory)][string]$CurrentHead,
                [int]$ApiExitCode = 0
            )

            $workflow = Get-Content -LiteralPath $script:repairPath -Raw
            $match = [regex]::Match(
                $workflow,
                '(?s)- name: Reject stale worker output before publication.*?run: \|\r?\n(?<script>.*?)\r?\ntimeout-minutes:'
            )
            if (-not $match.Success) { throw 'Cannot locate the native freshness check.' }
            $step = [scriptblock]::Create(($match.Groups['script'].Value -replace '(?m)^      ', ''))
            function gh {
                $global:LASTEXITCODE = $ApiExitCode
                return $CurrentHead
            }
            $names = @('PR_NUMBER', 'EXPECTED_HEAD_SHA', 'REPOSITORY')
            $original = @{}
            foreach ($name in $names) { $original[$name] = [Environment]::GetEnvironmentVariable($name) }
            $previousExitCode = $global:LASTEXITCODE
            try {
                $env:PR_NUMBER = '1'
                $env:EXPECTED_HEAD_SHA = 'a' * 40
                $env:REPOSITORY = 'test/repo'
                & $step
            } finally {
                foreach ($name in $names) { [Environment]::SetEnvironmentVariable($name, $original[$name]) }
                $global:LASTEXITCODE = $previousExitCode
            }
        }

            function Invoke-WorkerCancellation {
                param(
                    [switch]$KnownRun,
                    [switch]$LateDispatch,
                    [switch]$Completed,
                    [int]$CancelError = 0,
                    [switch]$CompletesDuringCancel
                )
                $root = Join-Path $TestDrive ([guid]::NewGuid().ToString('N'))
                [IO.Directory]::CreateDirectory($root) | Out-Null
                $controller = Get-Content -LiteralPath $script:controllerPath -Raw
                $match = [regex]::Match($controller, '(?ms)^      - name: Cancel unfinished detached worker\r?\n.*?^          script: \|\r?\n(?<script>.*?)(?=^      - name:)')
                if (-not $match.Success) { throw 'Cannot locate detached worker cancellation.' }
                $match.Value | Should -Match 'ADMITTED_PULL: \$\{\{ steps\.ci\.outputs\.pull \}\}'
                $bodyLiteral = ConvertTo-Json -InputObject ($match.Groups['script'].Value -replace '(?m)^            ', '') -Compress
                $nodeScript = @"
const assert = require('node:assert/strict');
const run = new (Object.getPrototypeOf(async function() {}).constructor)('github', 'context', 'core', $bodyLiteral);
const expected = 'Ensure Localization ensure-localization-1-' + 'a'.repeat(40) + '-10-2';
const context = { repo: { owner: 'test', repo: 'repo' }, runId: 10,
  payload: { workflow_run: { id: 30, run_attempt: 4 } } };
let listed = 0, cancelled = [], reads = 0;
Object.assign(process.env, {
  ADMITTED_PULL: JSON.stringify({ number: 1, head: { sha: 'a'.repeat(40) } }),
  GITHUB_RUN_ATTEMPT: '2', WORKER_RUN_ID: $(if ($KnownRun) { "'20'" } else { "''" })
});
global.setTimeout = cb => cb();
const github = { rest: { actions: {
  listWorkflowRuns: () => {},
  getWorkflowRun: async args => {
    if (args.run_id === 10) return { data: { created_at: '2026-11-10T00:00:00Z' } };
    assert.equal(args.run_id, 20);
    reads++;
    return { data: { status: $(
            if ($Completed) { "'completed'" }
            elseif ($CompletesDuringCancel) { "reads > 1 ? 'completed' : 'in_progress'" }
            else { "'in_progress'" }) } };
  },
  cancelWorkflowRun: async args => {
    assert.equal(args.run_id, 20);
    cancelled.push(args.run_id);
    if ($CancelError) throw Object.assign(new Error('cancel failed'), { status: $CancelError });
  }
} }, paginate: async (_, args) => {
  assert.equal(args.workflow_id, 'ghaw-pr-localization.lock.yml');
  assert.equal(args.created, '>=2026-11-10T00:00:00Z');
  if ($(if ($LateDispatch) { 'true' } else { 'false' }) && listed++ === 0) return [];
  return [
    { id: 21, display_title: expected + '-newer' },
    { id: 22, display_title: expected.replace('-10-2', '-10-1') },
    { id: 20, display_title: expected }
  ];
} };
run(github, context, { warning: () => {} }).then(() => {
  assert.deepEqual(cancelled, $(if ($Completed) { '[]' } else { '[20]' }));
}).catch(error => { console.error(error.message); process.exitCode = 1; });
"@
                $path = Join-Path $root 'cancel.js'
                [IO.File]::WriteAllText($path, $nodeScript)
                $output = & node $path 2>&1
                [pscustomobject]@{ ExitCode = $LASTEXITCODE; Output = ($output | Out-String) }
            }
    }

    It 'shares evidence guidance across all workflow sources and their compiled workflows' {
        $workflows = @(Get-ChildItem -LiteralPath $script:workflowRoot -Filter '*.md')
        $workflows.Count | Should -Be 6
        foreach ($workflow in $workflows) {
            Get-Content -LiteralPath $workflow.FullName -Raw | Should -Match 'shared/review-evidence\.md'
            Get-Content -LiteralPath (Join-Path $script:workflowRoot "$($workflow.BaseName).lock.yml") -Raw |
                Should -Match 'runtime-import \.github/workflows/shared/review-evidence\.md|Keep native checks, model judgments, and human-facing prose separate'
        }
    }

    It 'treats translator guidance as scope but ignores XML layout alone' {
        $controller = Get-Content -LiteralPath $script:controllerPath -Raw
        $scriptBody = [regex]::Match($controller, '(?ms)^      - name: Gate localization changes\r?\n.*?^        run: \|\r?\n(?<body>.*?)(?=^      - name:)').Groups['body'].Value
        $ast = [System.Management.Automation.Language.Parser]::ParseInput(($scriptBody -replace '(?m)^          ', ''), [ref]$null, [ref]$null)
        $fingerprint = $ast.Find({
            param($node)
            $node -is [System.Management.Automation.Language.FunctionDefinitionAst] -and
                $node.Name -eq 'Get-SemanticFingerprint'
        }, $true)
        $fingerprint | Should -Not -BeNullOrEmpty
        . (Join-Path $script:workflowRoot '../skills/ensure-localization/scripts/localization_checks.ps1')
        . ([scriptblock]::Create($fingerprint.Extent.Text))
        $source = Join-Path $TestDrive 'original.resw'
        $format = Join-Path $TestDrive 'format.resw'
        $context = Join-Path $TestDrive 'new-context.resw'
        '<root><data name="Open"><value>Open</value><comment>Verb for opening a window.</comment></data></root>' | Set-Content $source
        '<root>', '<data name="Open"><value>Open</value><comment>Verb for opening a window.</comment></data>', '</root>' | Set-Content $format
        '<root><data name="Open"><value>Open</value><comment>Adjective for an existing pane.</comment></data></root>' | Set-Content $context
        (Get-SemanticFingerprint $format) | Should -BeExactly (Get-SemanticFingerprint $source)
        (Get-SemanticFingerprint $context) | Should -Not -BeExactly (Get-SemanticFingerprint $source)
    }

    It 'keeps actual checks and native publication restrictions with one specialist' {
        $repair = Get-Content -LiteralPath $script:repairPath -Raw
        $lock = Get-Content -LiteralPath $script:lockPath -Raw
        $repair | Should -Match '\.github/skills/ensure-localization/SKILL\.md'
        $repair | Should -Match 'use\s+`report_incomplete` instead'
        $repair | Should -Match 'shared/localization-summary\.md'
        $repair | Should -Not -Match '(?m)^  - \.github/agents/localization\.agent\.md\r?$'
        $agentRoot = Join-Path $script:workflowRoot '../agents'
        @(Get-ChildItem -LiteralPath $agentRoot -Filter 'localization*.agent.md').Name |
            Should -BeExactly 'localization.agent.md'
        $profile = Get-Content -LiteralPath (Join-Path $agentRoot 'localization.agent.md') -Raw
        $profile | Should -Match "(?m)^tools: \['read', 'edit', 'search', 'execute', 'agent'\]\r?$"
        $lock | Should -Not -Match 'GH_AW_AGENT_FILE: "\.github/agents/localization\.agent\.md"'
        $lock | Should -Not -Match 'localization-verification'
        $lock | Should -Match '(?s)Bind trusted Localization reviewer and original patches.*Execute GitHub Copilot CLI'
        $lock | Should -Match 'group: localization-expert-'
        $repair | Should -Not -Match 'localization-review-gate'
        $repair | Should -Not -Match 'push-to-pull-request-branch|patch-format|allowed-files'
        $repair | Should -Match 'needs\.detection\.outputs\.detection_success == ''true'' && needs\.detection\.outputs\.detection_conclusion == ''success'''
        $lock | Should -Match 'deliver_localization_report'
        $lock | Should -Not -CMatch '(?m)(contents|issues):\s+write|create_issue|push_to_pull_request_branch|--allow-tool write|shell\(git (add|commit|checkout|merge|rm|switch)'
        $lock | Should -Not -Match '--allow-tool shell|shell\(pwsh'
    }

    It 'captures original review and comparison patches before inference on a read-only mount' {
        $repair = Get-Content -LiteralPath $script:repairPath -Raw
        $lock = Get-Content -LiteralPath $script:lockPath -Raw
        $repair | Should -Match '/localization-review:/tmp/gh-aw/localization-review:ro'
        $lock | Should -Match '/localization-review:/tmp/gh-aw/localization-review:ro'
        $compiledRun = [regex]::Match($lock, '(?m)^ +name: Bind trusted Localization reviewer and original patches\r?\n +run: (".*")\r?$').Groups[1].Value |
            ConvertFrom-Json
        foreach ($workflow in @($repair, $compiledRun)) {
            $workflow | Should -Match 'git show "\$WORKFLOW_SHA:\.github/skills/ensure-localization/SKILL\.md" > "\$evidence/SKILL\.md"'
            $workflow | Should -Match 'git show "\$WORKFLOW_SHA:\.github/skills/ensure-localization/scripts/localization_checks\.ps1"'
            $workflow | Should -Match '"\$REVIEW_BASE" "\$HEAD_SHA" -- "\$\{resources\[@\]\}" > "\$evidence/review\.patch"'
            $workflow | Should -Match '"\$COMPARISON_BASE" "\$HEAD_SHA" -- "\$\{resources\[@\]\}" > "\$evidence/comparison\.patch"'
        }
    }

    It 'fetches the admitted PR as objects without checking out candidate files' {
        $lock = Get-Content -LiteralPath $script:lockPath -Raw
        $lock | Should -Not -Match 'Checkout PR branch|checkout_pr_branch\.cjs|steps\.checkout-pr'
        $lock | Should -Match '(?s)Checkout repository \(gh-aw default\).*?ref: "\$\{\{ github\.workflow_sha \}\}"'
        $lock | Should -Match '(?s)Revalidate the CI attempt before allowing inference.*?Bind trusted Localization reviewer and original patches'

        $stage = [regex]::Match($lock, '(?m)^ +name: Bind trusted Localization reviewer and original patches\r?\n +run: (".*")\r?$').Groups[1].Value |
            ConvertFrom-Json
        $guard = [regex]::Match($lock, '(?m)^ +name: Ensure the worker did not edit localization resources\r?\n +run: (".*")\r?$').Groups[1].Value |
            ConvertFrom-Json
        $bash = if ($IsWindows) {
            Join-Path (git --exec-path) '..\..\..\bin\bash.exe'
        } else { 'bash' }
        $origin = Join-Path $TestDrive 'origin'
        $workspace = Join-Path $TestDrive 'workspace'
        $runner = Join-Path $TestDrive 'runner'
        $variables = @('RUNNER_TEMP', 'WORKFLOW_SHA', 'PR_NUMBER', 'REVIEW_BASE', 'COMPARISON_BASE', 'HEAD_SHA')
        $previous = @{}
        foreach ($name in $variables) { $previous[$name] = [Environment]::GetEnvironmentVariable($name) }
        git init -q $origin
        Push-Location $origin
        try {
            $fixtures = @{
                '.gitattributes' = '* text eol=lf'
                '.github/agents/localization.agent.md' = 'Trusted role'
                '.github/skills/ensure-localization/SKILL.md' = 'Trusted skill'
                '.github/skills/ensure-localization/scripts/localization_checks.ps1' = 'Trusted checks'
                '.github/scripts/ghaw-pr-localization/Invoke-LocalizationReviewChecks.ps1' = 'Trusted runner'
                'tools/wta/locales/fr-FR.yml' = 'Label: "Base"'
            }
            foreach ($path in $fixtures.Keys) {
                $parent = Split-Path -Parent $path
                if ($parent) { New-Item -ItemType Directory -Force $parent | Out-Null }
                Set-Content -LiteralPath $path -Value $fixtures[$path]
            }
            git add .
            git -c user.email=test@example.com -c user.name=Test -c commit.gpgsign=false commit -qm 'Trusted checkout'
            $env:WORKFLOW_SHA = git rev-parse HEAD
            git switch -q -c candidate
            'Label: "Intermediate"' | Set-Content 'tools/wta/locales/fr-FR.yml'
            git add .
            git -c user.email=test@example.com -c user.name=Test -c commit.gpgsign=false commit -qm 'Prior head'
            $env:REVIEW_BASE = git rev-parse HEAD
            'Label: "Candidate"' | Set-Content 'tools/wta/locales/fr-FR.yml'
            'Candidate role' | Set-Content '.github/agents/localization.agent.md'
            'Candidate file' | Set-Content 'candidate-only.txt'
            git add .
            git -c user.email=test@example.com -c user.name=Test -c commit.gpgsign=false commit -qm 'Admitted head'
            $env:HEAD_SHA = git rev-parse HEAD
            git update-ref refs/pull/42/head $env:HEAD_SHA
            git switch -q --detach $env:WORKFLOW_SHA
            git branch -D candidate | Out-Null
            git clone -q --no-local $origin $workspace
            Set-Location $workspace
            $env:PR_NUMBER = '42'
            $env:COMPARISON_BASE = $env:WORKFLOW_SHA
            $env:RUNNER_TEMP = $runner.Replace('\', '/')

            git cat-file -e $env:HEAD_SHA 2>$null
            $LASTEXITCODE | Should -Not -Be 0
            $output = & $bash -c ($stage -replace "`r", '') 2>&1
            $LASTEXITCODE | Should -Be 0 -Because ($output -join "`n")
            git rev-parse HEAD | Should -BeExactly $env:WORKFLOW_SHA
            Test-Path 'candidate-only.txt' | Should -BeFalse
            Get-Content "$runner/localization-review/ROLE.md" | Should -BeExactly 'Trusted role'
            Get-Content "$runner/localization-review/review.patch" -Raw | Should -Match '(?m)^-Label: "Intermediate"$'
            Get-Content "$runner/localization-review/comparison.patch" -Raw | Should -Match '(?m)^-Label: "Base"$'
            Get-Content "$runner/localization-review/comparison.patch" -Raw | Should -Match '(?m)^\+Label: "Candidate"$'

            $output = & $bash -c ($guard -replace "`r", '') 2>&1
            $LASTEXITCODE | Should -Be 0 -Because ($output -join "`n")
            'Added resource' | Set-Content 'tools/wta/locales/untracked.yaml'
            & $bash -c ($guard -replace "`r", '')
            $LASTEXITCODE | Should -Not -Be 0
            Remove-Item 'tools/wta/locales/untracked.yaml'
            'Changed resource' | Set-Content 'tools/wta/locales/fr-FR.yml'
            & $bash -c ($guard -replace "`r", '')
            $LASTEXITCODE | Should -Not -Be 0
            git restore 'tools/wta/locales/fr-FR.yml'

            git -C $origin update-ref refs/pull/42/head $env:REVIEW_BASE
            $output = & $bash -c ($stage -replace "`r", '') 2>&1
            $LASTEXITCODE | Should -Not -Be 0
            $output -join "`n" | Should -Match 'no longer matches the admitted localization revision'
            git switch -q --detach $env:HEAD_SHA
            & $bash -c ($guard -replace "`r", '')
            $LASTEXITCODE | Should -Not -Be 0
        } finally {
            Pop-Location
            foreach ($name in $variables) { [Environment]::SetEnvironmentVariable($name, $previous[$name]) }
        }
    }

    It 'admits only successful same-repository PR CI before dispatch and does not restore fork workers' {
        $controller = Get-Content -LiteralPath $script:controllerPath -Raw
        $controller | Should -Match "(?m)^  workflow_run:\s+workflows: \['PR CI'\]\s+types: \[completed\]"
        $controller | Should -Not -Match '(?m)^  pull_request(?:_target)?:|github\.event\.pull_request\b|context\.payload\.pull_request\b|ensure-localizationguide-forkedrepo|SAME_REPO|sameRepo'
        $controller | Should -Match "if: github\.event\.workflow_run\.conclusion == 'success' && github\.event\.workflow_run\.event == 'pull_request' && github\.event\.workflow_run\.head_repository\.id == github\.repository_id"
        $controller | Should -Match 'admitSourceReview\(github, context, process\.env\.GITHUB_SHA\)'
        $controller | Should -Match "id: gate\s+if: steps\.ci\.outputs\.pull != ''"
        $controller | Should -Match 'const worker = "ghaw-pr-localization\.lock\.yml";'
        $repair = Get-Content -LiteralPath $script:repairPath -Raw
        $lock = Get-Content -LiteralPath $script:lockPath -Raw
        $repair | Should -Not -Match 'same_repo'
        $lock | Should -Not -Match 'same_repo'
        Test-Path -LiteralPath (Join-Path $script:workflowRoot 'ensure-localizationguide-forkedrepo.md') | Should -BeFalse
        Test-Path -LiteralPath (Join-Path $script:workflowRoot 'ensure-localizationguide-forkedrepo.lock.yml') | Should -BeFalse
    }

    It 'requires CI provenance at detached dispatch and revalidates it before inference' {
        $repair = Get-Content -LiteralPath $script:repairPath -Raw
        $lock = Get-Content -LiteralPath $script:lockPath -Raw
        foreach ($workflow in @($repair, $lock)) {
            foreach ($inputName in @('ci_run_id', 'ci_run_attempt')) {
                $workflow | Should -Match "(?m)^      ${inputName}:\s+description: [^\r\n]+\s+required: true\s+type: string"
            }
            $step = [regex]::Match($workflow, '(?ms)^ +(?:- )?name: Revalidate the CI attempt before allowing inference\r?\n(?<body>.*?)(?=^ +-(?: |$)|\z)').Groups['body'].Value
            $step | Should -Match '\.github/scripts/shared/pr-review-admission\.mjs'
            $step | Should -Match 'const input = context\.payload\.inputs;'
            $step | Should -Match 'id: Number\(input\.ci_run_id\), run_attempt: Number\(input\.ci_run_attempt\)'
            $step | Should -Match 'admitSourceReview\(github, context, process\.env\.GITHUB_SHA, \{ pull, source \}\)'
            $step | Should -Match 'throw Error\(''Localization requires successful PR CI'
        }
    }

    It 'still rejects stale or unreadable PR heads before publication' {
        { Invoke-WorkerFreshnessCheck -CurrentHead ('a' * 40) } | Should -Not -Throw
        { Invoke-WorkerFreshnessCheck -CurrentHead ('b' * 40) } | Should -Throw '*Stale localization output rejected*'
        { Invoke-WorkerFreshnessCheck -CurrentHead 'not-a-sha' } | Should -Throw '*invalid current head SHA*'
        { Invoke-WorkerFreshnessCheck -CurrentHead ('a' * 40) -ApiExitCode 1 } | Should -Throw '*Failed to read the current head SHA*'
    }

    It 'retains historical evidence and reviews localized-only changes against the authority' {
        $repair = Get-Content -LiteralPath $script:repairPath -Raw
        $repair | Should -Match 'historical\s+evidence only'
        $repair | Should -Match 'pre-deletion snapshots'
    }

    It 'runs trusted immutable snapshot checks before dispatch and gates reports on native completion' {
        $lock = Get-Content -LiteralPath $script:lockPath -Raw
        $controller = Get-Content -LiteralPath $script:controllerPath -Raw
        $gate = [regex]::Match($controller, 'step\.name === "([^"]+)"\s*&&').Groups[1].Value
        $gate | Should -Not -BeNullOrEmpty
        $lock | Should -Match "(?s)Ingest agent output.*Ensure the worker did not edit localization resources.*Reject stale worker output before publication.*name: $([regex]::Escape($gate))"
        $lock | Should -Match '(?s)  deliver_localization_report:.*?needs\.detection\.outputs\.detection_success == ''true''.*?needs\.detection\.outputs\.detection_conclusion == ''success'''
        $lock | Should -Not -Match '(?m)^  safe_outputs:'
        $lock | Should -Match 'report_incomplete_handler\.cjs'
        $lock | Should -Not -Match 'Check out trusted localization verification|verify-localization\.ps1'
        $controller | Should -Match '(?s)Checkout trusted workflow policy.*?Check immutable localization snapshots.*?verify-localization\.ps1.*?Dispatch and wait'
        Get-Content -LiteralPath (Join-Path $script:workflowRoot 'shared/localization-summary.md') -Raw |
            Should -Not -Match '\[regex\]|ReadAllText'
    }

    It 'stages bounded checks from the trusted workflow revision' {
        foreach ($file in @($script:repairPath, $script:lockPath)) {
            $workflow = Get-Content -LiteralPath $file -Raw
            $workflow | Should -Match '(?s)Check out CI admission policy.*?ref: \$\{\{ github\.workflow_sha \}\}'
            $workflow | Should -Match 'git show.*WORKFLOW_SHA:\.github/scripts/ghaw-pr-localization/Invoke-LocalizationReviewChecks\.ps1'
            $workflow | Should -Match 'LOCALIZATION_HEAD: \$\{\{ github\.event\.inputs\.expected_head_sha \}\}'
            $workflow | Should -Match 'LOCALIZATION_REVIEW_BASE: \$\{\{ github\.event\.inputs\.review_base_sha \}\}'
            $workflow | Should -Match 'LOCALIZATION_COMPARISON_BASE: \$\{\{ github\.event\.inputs\.comparison_base_sha \}\}'
            $workflow | Should -Not -Match 'LOCALIZATION_(HEAD|REVIEW_BASE|COMPARISON_BASE)='
        }
    }

    It 'cancels only the correlated detached run, including delayed dispatch and completion races' {
        (Invoke-WorkerCancellation -KnownRun).ExitCode | Should -Be 0
        (Invoke-WorkerCancellation -LateDispatch).ExitCode | Should -Be 0
        (Invoke-WorkerCancellation -Completed).ExitCode | Should -Be 0
        (Invoke-WorkerCancellation -CancelError 409 -CompletesDuringCancel).ExitCode | Should -Be 0
        foreach ($status in @(409, 403)) {
            $result = Invoke-WorkerCancellation -CancelError $status
            $result.ExitCode | Should -Be 1
            $result.Output.Trim() | Should -BeExactly 'cancel failed'
        }
    }

    It 'reports only numeric correlated worker links on failure (<Case>)' -TestCases @(
        @{ Case = 'failed'; Conclusion = 'failure'; RunId = '20'; ExitCode = 1; Link = $true }
        @{ Case = 'unknown'; Conclusion = ''; RunId = '20'; ExitCode = 1; Link = $true }
        @{ Case = 'missing ID'; Conclusion = 'failure'; RunId = ''; ExitCode = 1; Link = $false }
        @{ Case = 'malformed ID'; Conclusion = 'failure'; RunId = '20/anything'; ExitCode = 1; Link = $false }
        @{ Case = 'success'; Conclusion = 'success'; RunId = '20'; ExitCode = 0; Link = $false }
    ) {
        param($Case, $Conclusion, $RunId, $ExitCode, $Link)

        $controller = Get-Content -LiteralPath $script:controllerPath -Raw
        $gate = [regex]::Match($controller, '(?ms)^      - name: Enforce internal worker success\r?\n.*?^        run: \|\r?\n(?<body>.*?)(?=^      - name:)')
        $gate.Success | Should -BeTrue
        $step = Join-Path $TestDrive 'enforce-worker-success.sh'
        [IO.File]::WriteAllText($step, ($gate.Groups['body'].Value -replace '(?m)^          ', '' -replace "`r", ''))
        $summary = Join-Path $TestDrive 'worker-summary.md'
        [IO.File]::WriteAllText($summary, '')
        # On Windows, use Git Bash rather than the WSL launcher.
        $bash = if ($IsWindows -or $env:OS -eq 'Windows_NT') {
            Join-Path (Split-Path (Split-Path (Get-Command git.exe).Source)) 'bin/bash.exe'
        } else { 'bash' }

        $values = @{
            WORKER_CONCLUSION = $Conclusion; WORKER_RUN_ID = $RunId
            REVIEW_MODE = 'delta'
            GITHUB_SERVER_URL = 'https://github.example.test'; GITHUB_REPOSITORY = 'test/repo'
            GITHUB_STEP_SUMMARY = $summary
        }
        $original = @{}
        try {
            foreach ($name in $values.Keys) {
                $original[$name] = [Environment]::GetEnvironmentVariable($name)
                [Environment]::SetEnvironmentVariable($name, $values[$name])
            }
            $output = & $bash --noprofile --norc -eo pipefail $step
            $LASTEXITCODE | Should -Be $ExitCode
            if ($ExitCode -eq 1) {
                $output | Should -Be '::error::The internal localization worker did not succeed.'
            }
            $expected = if ($ExitCode -eq 1) { "## Localization · Review`n`n**Incomplete: inspect the worker failure and rerun.**`n`nCoverage: Delta — planned scope not verified." } else { '' }
            if ($Link) { $expected += "`n`n[View the internal localization worker run](https://github.example.test/test/repo/actions/runs/20)" }
            ([IO.File]::ReadAllText($summary)).Trim() | Should -BeExactly $expected
            $gate.Value | Should -Match 'WORKER_RUN_ID: \$\{\{ steps\.worker\.outputs\.run_id \}\}'
        } finally {
            foreach ($name in $original.Keys) { [Environment]::SetEnvironmentVariable($name, $original[$name]) }
        }
    }

    It 'dispatches with CI run provenance and requires native completion for controller success' {
        $controller = Get-Content -LiteralPath $script:controllerPath -Raw
        $match = [regex]::Match($controller, '(?ms)^      - name: Dispatch and wait for internal GHAW\r?\n.*?^          script: \|\r?\n(?<script>.*?)(?=^      - name:)')
        $match.Success | Should -BeTrue
        $match.Value | Should -Match 'PR_NUMBER: \$\{\{ fromJSON\(steps\.ci\.outputs\.pull \|\| ''\{\}''\)\.number \}\}'
        $match.Value | Should -Match 'EXPECTED_HEAD_SHA: \$\{\{ fromJSON\(steps\.ci\.outputs\.pull \|\| ''\{\}''\)\.head\.sha \}\}'
        $bodyLiteral = ConvertTo-Json -InputObject ($match.Groups['script'].Value -replace '(?m)^            ', '') -Compress
        foreach ($case in @(
            @{ Agent = 'success'; Gate = 'success'; Run = 'success'; Expected = 'success' }
            @{ Agent = 'success'; Gate = 'success'; Run = 'success'; Expected = 'success'; ListFallback = $true }
            @{ Agent = 'success'; Gate = 'success'; Run = 'success'; Delivery = 'skipped'; Expected = 'failure' }
            @{ Agent = 'success'; Gate = 'success'; Run = 'success'; Detector = 'failure'; Expected = 'failure' }
            @{ Agent = 'success'; Gate = ''; Run = 'success'; Expected = 'failure' }
            @{ Agent = 'success'; Gate = 'failure'; Run = 'success'; Expected = 'failure' }
            @{ Agent = 'skipped'; Gate = ''; Run = 'success'; Expected = 'failure' }
            @{ Agent = 'failure'; Gate = 'success'; Run = 'failure'; Expected = 'failure' }
            @{ Agent = 'success'; Gate = 'success'; Run = 'success'; WrongWorkflow = $true }
        )) {
            $caseLiteral = ConvertTo-Json -InputObject $case -Compress
            $nodeScript = @"
const assert = require('node:assert/strict');
const fixture = $caseLiteral;
const run = new (Object.getPrototypeOf(async function() {}).constructor)('github', 'context', 'core', $bodyLiteral);
const context = { repo: { owner: 'test', repo: 'repo' }, runId: 10,
  payload: { workflow_run: { id: 30, run_attempt: 4 } } };
const head = 'c'.repeat(40);
Object.assign(process.env, { REVIEW_MODE: 'delta', REVIEW_BASE_SHA: 'b'.repeat(40),
  COMPARISON_BASE_SHA: 'a'.repeat(40), PRIOR_COMMENT_ID: '99',
  PR_NUMBER: '1', EXPECTED_HEAD_SHA: head, EXPECTED_BASE_SHA: 'd'.repeat(40),
  HEAD_REF: 'feature', BASE_REF: 'main', HEAD_REPO: 'test/repo', GITHUB_RUN_ATTEMPT: '2' });
let dispatched = 0, listed = 0, dispatchId;
global.setTimeout = cb => cb();
const github = {
  request: async (route, { workflow_id, ref, inputs }) => {
    dispatched++;
    assert.equal(route, 'POST /repos/{owner}/{repo}/actions/workflows/{workflow_id}/dispatches');
    assert.equal(workflow_id, 'ghaw-pr-localization.lock.yml');
    assert.equal(ref, 'main');
    assert.equal(inputs.pr_number, '1');
    assert.equal(inputs.expected_head_sha, head);
    assert.equal(inputs.ci_run_id, '30');
    assert.equal(inputs.ci_run_attempt, '4');
    assert.equal(inputs.dispatch_id, 'ensure-localization-1-' + head + '-10-2');
    assert.deepEqual(JSON.parse(inputs.aw_context), {
      item_type: 'pull_request', item_number: 1, repo: 'test/repo', event_type: 'pull_request',
      head_sha: head, base_sha: 'd'.repeat(40), comparison_base_sha: 'a'.repeat(40),
      root_repo: 'test/repo', root_run_id: '10', root_workflow_id: 'ghaw-pr-localization-controller'
    });
    assert.equal(inputs.review_mode, 'delta');
    assert.equal(inputs.review_base_sha, 'b'.repeat(40));
    assert.equal(inputs.comparison_base_sha, 'a'.repeat(40));
    assert.equal(inputs.prior_comment_id, '99');
    dispatchId = inputs.dispatch_id;
    return { data: fixture.ListFallback ? {} : { workflow_run_id: 20 } };
  },
  rest: { actions: {
    listWorkflowRuns: async ({ workflow_id, event, branch }) => {
      listed++;
      assert.equal(workflow_id, 'ghaw-pr-localization.lock.yml');
      assert.equal(event, 'workflow_dispatch');
      assert.equal(branch, 'main');
      return { data: { workflow_runs: [
        { id: 21, created_at: '2000-01-01T00:00:00Z', display_title: 'Ensure Localization ' + dispatchId },
        { id: 20, created_at: new Date().toISOString(), display_title: 'Ensure Localization ' + dispatchId }
      ] } };
    },
    getWorkflowRun: async ({ run_id }) => {
      assert.equal(run_id, 20);
      return { data: { status: 'completed', conclusion: fixture.Run, html_url: 'https://example.test/20',
        path: fixture.WrongWorkflow ? '.github/workflows/other.yml' : '.github/workflows/ghaw-pr-localization.lock.yml',
        event: 'workflow_dispatch', head_branch: 'main', display_title: 'Ensure Localization ' + dispatchId, run_attempt: 3 } };
    },
    listJobsForWorkflowRunAttempt: () => {}
  } },
  paginate: async (method, args) => {
    assert.equal(method, github.rest.actions.listJobsForWorkflowRunAttempt);
    assert.equal(args.attempt_number, 3);
    return [
      { name: 'agent', status: 'completed', conclusion: fixture.Agent },
      { name: 'detection', status: 'completed', conclusion: fixture.Detector ?? 'success' },
      { name: 'deliver_localization_report', status: 'completed', conclusion: fixture.Delivery ?? 'success',
        steps: fixture.Gate ? [{ name: 'Require complete localization report before publication', status: 'completed', conclusion: fixture.Gate }] : [] }
    ];
  }
};
const outputs = {};
run(github, context, { setOutput: (key, value) => outputs[key] = value, warning: () => {} })
  .then(() => {
    assert.equal(dispatched, 1);
    assert.equal(listed, fixture.ListFallback ? 1 : 0);
    assert.equal(outputs.run_id, '20');
    assert.equal(outputs.run_attempt, '3');
    assert.equal(outputs.worker, 'ghaw-pr-localization.lock.yml');
    assert.equal(outputs.conclusion, fixture.Expected);
  })
  .catch(error => {
    if (fixture.WrongWorkflow) assert.match(error.message, /worker identity did not match/);
    else { console.error(error.message); process.exitCode = 1; }
  });
"@
            $path = Join-Path $TestDrive 'worker-outcome.js'
            [IO.File]::WriteAllText($path, $nodeScript)
            $output = & node $path 2>&1
            $LASTEXITCODE | Should -Be 0 -Because ($output | Out-String)
        }
    }

    It 'publishes a checkpoint only after worker success and completed snapshot checks' {
        $controller = Get-Content -LiteralPath $script:controllerPath -Raw
        $controller | Should -Match '(?s)Dispatch and wait for internal GHAW.*?if: steps\.plan\.outputs\.mode == ''full'' \|\| steps\.plan\.outputs\.mode == ''delta'''
        $controller | Should -Match @'
Upsert completed localization checkpoint\s+id: checkpoint\s+if: >-\s+steps\.worker\.outputs\.conclusion == 'success' &&\s+steps\.snapshots\.outcome == 'success' &&\s+\(steps\.snapshots\.outputs\.snapshot_status == 'PASS' \|\| steps\.snapshots\.outputs\.snapshot_status == 'FIXABLE'\)\s+uses:
'@
        $repair = Get-Content -LiteralPath $script:repairPath -Raw
        $repair | Should -Match '(?s)Fetch prior localization review as evidence.*?getComment\(\{ \.\.\.context\.repo, comment_id: id \}\).*?localization-prior-review\.md'
        $repair | Should -Match 'gh-aw-review-run:'
        $controller | Should -Match '(?s)reportMarker.*?decideReview\(\{.*?test\(reportMarker.*?\? prior : undefined'
    }

    It 'publishes the final PR-head check after checkpoint and thread publication using the controller outcome' {
        $controller = Get-Content -LiteralPath $script:controllerPath -Raw
        $controller | Should -Not -Match 'resolve_final_head|repair_verified|localization-expert'
        $verify = [regex]::Match($controller, '(?ms)^      - name: Check immutable localization snapshots\r?\n(?<step>.*?)(?=^      - name:)').Groups['step'].Value
        $verify | Should -Match "steps\.gate\.outputs\.has_resources == 'true'"
        $verify | Should -Match 'COMPARISON_BASE_SHA: \$\{\{ steps\.gate\.outputs\.comparison_base_sha \}\}'
        $verify | Should -Match '(?s)\.github/scripts/ghaw-pr-localization/verify-localization\.ps1.*?-ComparisonBase \$env:COMPARISON_BASE_SHA -ExpectedHead \$env:HEAD_SHA'
        $check = [regex]::Match($controller, '(?ms)^      - name: Publish localization check on the PR head\r?\n(?<step>.*?)(?=^      - name:|\z)').Groups['step'].Value
        $check | Should -Match "if: .*!cancelled\(\).*steps\.ci\.outputs\.pull != ''.*steps\.gate\.outputs\.has_resources == 'true'.*steps\.gate\.outcome == 'failure'"
        $check | Should -Match 'ADMITTED_PULL: \$\{\{ steps\.ci\.outputs\.pull \}\}'
        $check | Should -Match 'REVIEW_STATUS: \$\{\{ job\.status \}\}'
        $check | Should -Match 'WORKER_RUN_ID: \$\{\{ steps\.worker\.outputs\.run_id \}\}'
        $body = ($check -split 'script: \|\r?\n', 2)[1] -replace '(?m)^            ', ''
        $bodyLiteral = ConvertTo-Json -InputObject $body -Compress
        $nodeScript = @"
const assert = require('node:assert/strict');
const run = new (Object.getPrototypeOf(async function() {}).constructor)('github', 'context', 'core', 'process', 'require', $bodyLiteral);
const head = 'a'.repeat(40), base = 'b'.repeat(40);
const context = { repo: { owner: 'test', repo: 'repo' }, runId: 10,
  payload: { workflow_run: { id: 30, run_attempt: 4 } } };
const pull = { state: 'open', head: { sha: head }, base: { sha: base } };
const checks = [], summaries = [];
const github = { rest: { pulls: { get: async args => {
  assert.deepEqual(args, { owner: 'test', repo: 'repo', pull_number: 1 });
  return { data: pull };
} },
  checks: { create: async check => checks.push(check) } } };
const core = { summary: { addRaw(text) { summaries.push(text); return this; }, async write() {} } };
const env = { ADMITTED_PULL: JSON.stringify({ number: 1, head: { sha: head }, base: { sha: base } }),
  REVIEW_MODE: 'skip', SNAPSHOT_OUTCOME: 'success', SNAPSHOT_STATUS: 'PASS', REVIEW_STATUS: 'success',
  GITHUB_SERVER_URL: 'https://github.example.test', GITHUB_RUN_ATTEMPT: '2',
  CONTROLLER_RUN_URL: 'https://github.example.test/test/repo/actions/runs/10' };
const publish = () => run(github, context, core, { env }, () => assert.fail('Skip or failure must not read a worker artifact'));
(async () => {
  await publish();
  assert.equal(checks[0].head_sha, head);
  assert.equal(checks[0].name, 'Localization review');
  assert.equal(checks[0].status, 'completed');
  assert.equal(checks[0].details_url, env.CONTROLLER_RUN_URL);
  assert.equal(checks[0].external_id, 'ensure-localization:v1:10:2:skipped');
  assert.equal(checks[0].conclusion, 'success');
  assert.equal(checks[0].output.summary, summaries[0]);
  const retained = '## Localization · Review\n\n**AI review skipped. Prior AI verdict retained.**\n\nCoverage: Delta — no in-scope files changed since the last completed review. ';
  assert.equal(summaries[0], retained + 'Full PR snapshot checks passed.');
  env.SNAPSHOT_STATUS = 'FIXABLE';
  await publish();
  assert.equal(checks[1].external_id, 'ensure-localization:v1:10:2:skipped');
  assert.equal(checks[1].conclusion, 'success');
  assert.match(summaries[1], /Full PR snapshot checks found actionable issues/);
  env.REVIEW_MODE = 'delta';
  env.WORKER_CONCLUSION = 'success';
  // Checkpoint or thread publication can fail even after the worker succeeds.
  env.REVIEW_STATUS = 'failure';
  env.WORKER_RUN_ID = '20';
  await publish();
  assert.equal(checks[2].head_sha, head);
  assert.equal(checks[2].external_id, 'ensure-localization:v1:10:2:incomplete');
  assert.equal(checks[2].conclusion, 'failure');
  assert.equal(checks[2].details_url, env.CONTROLLER_RUN_URL);
  const incomplete = '**Localization review incomplete. This is not a verdict.**\n\n' +
    'Target SHA: ' + head + '\n\n' +
    'Inspect the failing gate in the [controller run](https://github.example.test/test/repo/actions/runs/10/attempts/2). ' +
    'Do not assume a previous report applies to this SHA.';
  assert.equal(checks[2].output.summary, incomplete +
    '\n\n[Worker run](https://github.example.test/test/repo/actions/runs/20)');
  // An early gate failure may have no correlated worker.
  env.WORKER_CONCLUSION = '';
  for (const id of ['', '20](https://invalid.example)']) {
    env.WORKER_RUN_ID = id;
    await publish();
    assert.equal(checks.at(-1).conclusion, 'failure');
    assert.equal(checks.at(-1).output.summary, incomplete);
  }
  pull.head.sha = 'e'.repeat(40);
  await assert.rejects(publish(), /head or base changed/);
  pull.head.sha = head;
  assert.equal(checks.length, 5);
  env.WORKER_CONCLUSION = 'success';
  env.REVIEW_STATUS = 'success';
  env.RUNNER_TEMP = 'runner-temp';
  // A successful worker without a published checkpoint is not a complete report.
  await publish();
  assert.equal(checks.at(-1).external_id, 'ensure-localization:v1:10:2:incomplete');
  env.CHECKPOINT_ID = '123';
  await run(github, context, core, { env }, name => {
    if (name === 'path') return require(name);
    assert.equal(name, 'fs');
    return { readFileSync: () => 'Verified worker summary.' };
  });
  assert.equal(checks.at(-1).head_sha, head);
  assert.equal(checks.at(-1).conclusion, 'success');
  assert.equal(checks.at(-1).external_id, 'ensure-localization:v1:10:2:complete');
  assert.equal(checks.at(-1).output.summary, 'Verified worker summary.');
  pull.head.sha = 'd'.repeat(40);
  await assert.rejects(publish(), /head or base changed/);
  pull.head.sha = head;
  pull.base.sha = 'c'.repeat(40);
  await assert.rejects(publish(), /head or base changed/);
  pull.base.sha = base;
  pull.state = 'closed';
  await assert.rejects(publish(), /head or base changed/);
  assert.equal(checks.length, 7);
  pull.state = 'open';
  env.WORKER_CONCLUSION = '';
  env.WORKER_RUN_ID = '';
  delete env.CHECKPOINT_ID;
  for (const [mode, outcome, status] of [
    ['skip', 'failure', 'PASS'],
    ['skip', 'success', undefined],
    ['skip', 'success', 'BLOCKED'],
    ['', 'skipped', undefined],
    ['skip', undefined, 'FIXABLE'],
  ]) {
    env.REVIEW_MODE = mode;
    env.SNAPSHOT_OUTCOME = outcome;
    env.SNAPSHOT_STATUS = status;
    await publish();
    assert.equal(checks.at(-1).external_id, 'ensure-localization:v1:10:2:incomplete', JSON.stringify([mode, outcome, status]));
    assert.equal(checks.at(-1).conclusion, 'failure');
    assert.equal(checks.at(-1).output.summary, incomplete);
  }
})().catch(error => { console.error(error); process.exitCode = 1; });
"@
        $path = Join-Path $TestDrive 'skip-check.js'
        [IO.File]::WriteAllText($path, $nodeScript)
        $output = & node $path 2>&1
        $LASTEXITCODE | Should -Be 0 -Because ($output | Out-String)
        $check | Should -Match 'SNAPSHOT_OUTCOME: \$\{\{ steps\.snapshots\.outcome \}\}'
        $stepNames = [regex]::Matches($controller, '(?m)^      - name: (?<name>[^\r\n]+)').Groups |
            Where-Object Name -eq 'name'
        $stepNames[-2].Value | Should -Be 'Upsert completed localization checkpoint'
        $stepNames[-1].Value | Should -Be 'Publish localization check on the PR head'
    }

    It 'updates only the established checkpoint on the final validated PR head' {
        $controller = Get-Content -LiteralPath $script:controllerPath -Raw
        $match = [regex]::Match($controller, '(?ms)^      - name: Upsert completed localization checkpoint\r?\n.*?^          script: \|\r?\n(?<script>.*?)(?=^      - name:|\z)')
        $match.Success | Should -BeTrue
        $match.Value | Should -Match 'ADMITTED_PULL: \$\{\{ steps\.ci\.outputs\.pull \}\}'
        $bodyLiteral = ConvertTo-Json -InputObject ($match.Groups['script'].Value -replace '(?m)^            ', '') -Compress
        $workspace = ConvertTo-Json -InputObject (Resolve-Path (Join-Path $script:workflowRoot '../..')).Path -Compress
        $tempPath = ConvertTo-Json -InputObject $TestDrive -Compress
        $nodeScript = @"
const assert = require('node:assert/strict');
const { execFileSync } = require('node:child_process');
const fs = require('node:fs');
const path = require('node:path');
const { pathToFileURL } = require('node:url');
const execute = new (Object.getPrototypeOf(async function() {}).constructor)('github', 'context', 'require', 'core', $bodyLiteral);
const run = (github, context, require) => execute(github, context, require, {
  setOutput: (key, value) => assert.deepEqual([key, value], ['comment_id', '21'])
});
const expectedHead = execFileSync('git', ['rev-parse', 'HEAD'], { cwd: $workspace, encoding: 'utf8' }).trim();
const comparisonBase = 'b'.repeat(40), observedBase = 'c'.repeat(40);
Object.assign(process.env, { GITHUB_WORKSPACE: $workspace, RUNNER_TEMP: $tempPath,
  GITHUB_RUN_ATTEMPT: '2', COMPARISON_BASE_SHA: comparisonBase,
  ADMITTED_PULL: JSON.stringify({ number: 1, head: { sha: expectedHead }, base: { sha: observedBase } }) });
const folder = path.join(process.env.RUNNER_TEMP, 'localization-summary');
fs.mkdirSync(folder);
const summary = '<!-- reviewed-head: forged -->' + '\n' + 'x'.repeat(64800) + '\nVerified summary.';
fs.writeFileSync(path.join(folder, 'localization-summary.md'), summary);
const context = { repo: { owner: 'test', repo: 'repo' }, runId: 10,
  payload: { workflow_run: { id: 30, run_attempt: 4 } } };
const comment = { id: 21, user: { login: 'github-actions[bot]' }, body: '<!-- ensure-localization -->\nOld summary.' };
let existing = true, liveHead = expectedHead, liveBase = observedBase, writes = [];
const write = async args => { writes.push(args); return { data: { id: 21 } }; };
const github = { paginate: async () => [
    { ...comment, id: 22, user: { login: 'someone' } },
    ...(existing ? [comment] : [])
  ], rest: {
    issues: { listComments: () => {}, updateComment: write, createComment: write },
    pulls: { get: async () => ({ data: { state: 'open', head: { sha: liveHead }, base: { sha: liveBase } } }) }
} };
(async () => {
  await run(github, context, require);
  assert.equal(writes[0].comment_id, 21);
  assert.deepEqual(writes[0].body.split('\n', 5), [
    '<!-- ensure-localization -->', '<!-- reviewed-head: ' + expectedHead + ' -->',
    '<!-- comparison-base: ' + comparisonBase + ' -->', '<!-- review-state: complete -->',
    '<!-- gh-aw-review-run: 10:2 -->']);
  assert.ok(writes[0].body.endsWith(summary));
  const { decideReview } = await import(pathToFileURL(path.join($workspace, '.github/scripts/shared/incremental-review.mjs')));
  assert.equal(decideReview({ workflow: 'ensure-localization', cwd: $workspace, head: expectedHead,
    base: comparisonBase, comment: { id: 21, body: writes[0].body } }).mode, 'skip');
  existing = false;
  // A new controller definition can execute before the helper exists on the trusted base.
  await run(github, context, name => name === 'node:url' ? {
    pathToFileURL: value => pathToFileURL(value.endsWith('review-threads.mjs')
      ? path.join($tempPath, 'not-on-base.mjs') : value)
  } : require(name));
  assert.equal(writes[1].issue_number, 1);
  assert.ok(writes[1].body.endsWith(summary));
  fs.writeFileSync(path.join(folder, 'localization-summary.md'), 'x'.repeat(65536));
  await assert.rejects(run(github, context, require), /comment limit/);
  liveHead = 'd'.repeat(40);
  await assert.rejects(run(github, context, require), /revisions changed/);
  liveHead = expectedHead;
  liveBase = comparisonBase;
  await assert.rejects(run(github, context, require), /revisions changed/);
  assert.equal(writes.length, 2);
})().catch(error => { console.error(error.message); process.exitCode = 1; });
"@
        $path = Join-Path $TestDrive 'checkpoint.js'
        [IO.File]::WriteAllText($path, $nodeScript)
        $output = & node $path 2>&1
        $LASTEXITCODE | Should -Be 0 -Because ($output | Out-String)
    }
}
