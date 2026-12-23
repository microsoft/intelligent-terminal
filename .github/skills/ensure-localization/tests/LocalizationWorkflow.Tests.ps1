#Requires -Modules @{ ModuleName='Pester'; ModuleVersion='5.0.0' }

Describe 'Localization workflow contracts' -Tag 'Unit' {
    BeforeAll {
        $script:workflowRoot = Join-Path $PSScriptRoot '..\..\..\workflows'
        $script:repairPath = Join-Path $script:workflowRoot 'ensure-localization.md'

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
                $controller = Get-Content -LiteralPath (Join-Path $script:workflowRoot 'ensure-localization-controller.yml') -Raw
                $match = [regex]::Match($controller, '(?ms)^      - name: Cancel unfinished detached worker\r?\n.*?^          script: \|\r?\n(?<script>.*?)(?=^      - name:)')
                if (-not $match.Success) { throw 'Cannot locate detached worker cancellation.' }
                $bodyLiteral = ConvertTo-Json -InputObject ($match.Groups['script'].Value -replace '(?m)^            ', '') -Compress
                $nodeScript = @"
const assert = require('node:assert/strict');
const run = new (Object.getPrototypeOf(async function() {}).constructor)('github', 'context', 'core', $bodyLiteral);
const expected = 'Ensure Localization ensure-localization-1-' + 'a'.repeat(40) + '-10-2';
const context = { repo: { owner: 'test', repo: 'repo' }, runId: 10, runAttempt: 2,
  payload: { pull_request: { number: 1, head: { sha: 'a'.repeat(40) } } } };
let listed = 0, cancelled = [], reads = 0;
process.env.WORKER_RUN_ID = $(if ($KnownRun) { "'20'" } else { "''" });
global.setTimeout = cb => cb();
const github = { rest: { actions: {
  listWorkflowRuns: () => {},
  getWorkflowRun: async args => {
    if (args.run_id === 10) return { data: { created_at: '2026-11-10T00:00:00Z' } };
    reads++;
    return { data: { status: $(
            if ($Completed) { "'completed'" }
            elseif ($CompletesDuringCancel) { "reads > 1 ? 'completed' : 'in_progress'" }
            else { "'in_progress'" }) } };
  },
  cancelWorkflowRun: async args => {
    cancelled.push(args.run_id);
    if ($CancelError) throw Object.assign(new Error('cancel failed'), { status: $CancelError });
  }
} }, paginate: async (_, args) => {
  assert.equal(args.workflow_id, 'ensure-localization.lock.yml');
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

    It 'shares evidence guidance across all six sources and compiled workflows' {
        $workflows = @(Get-ChildItem -LiteralPath $script:workflowRoot -Filter '*.md')
        $workflows.Count | Should -Be 6
        foreach ($workflow in $workflows) {
            Get-Content -LiteralPath $workflow.FullName -Raw | Should -Match 'shared/review-evidence\.md'
            Get-Content -LiteralPath (Join-Path $script:workflowRoot "$($workflow.BaseName).lock.yml") -Raw |
                Should -Match 'runtime-import \.github/workflows/shared/review-evidence\.md|Keep native checks, model judgments, and human-facing prose separate'
        }
    }

    It 'keeps actual checks, independent review, and native publication restrictions' {
        $repair = Get-Content -LiteralPath $script:repairPath -Raw
        $lock = Get-Content -LiteralPath (Join-Path $script:workflowRoot 'ensure-localization.lock.yml') -Raw
        $repair | Should -Match '\.github/skills/ensure-localization/SKILL\.md'
        $repair | Should -Match 'appropriate native incomplete outcome'
        $repair | Should -Match 'shared/localization-summary\.md'
        $repair | Should -Match 'independent review'
        $repair | Should -Match 'actual returned `PASS` before requesting any branch write'
        $repair | Should -Match 'agent_type: "Localization Reviewer"'
        $repair | Should -Match '## agent: `localization-reviewer`'
        $repair | Should -Not -Match 'localization-review-gate'
        $repair | Should -Match '(?s)allowed-files:.*src/cascadia/\*\*/Resources/\*\.resw.*tools/wta/locales/\*\.yml'
        $repair | Should -Match 'protected-files: blocked'
        $repair | Should -Match 'fallback-as-pull-request: false'
        $repair | Should -Match 'needs\.agent\.result == ''success'''
        $lock | Should -Match '(?ms)^  safe_outputs:.*?permissions:\s+contents:\s+write\s+pull-requests:\s+read'
    }

    It 'retains same-repository dispatch and does not restore fork workers' {
        $controller = Get-Content -LiteralPath (Join-Path $script:workflowRoot 'ensure-localization-controller.yml') -Raw
        $controller | Should -Match '(?m)^  pull_request:'
        $controller | Should -Not -Match 'pull_request_target:|ensure-localizationguide-forkedrepo|SAME_REPO|sameRepo'
        $controller | Should -Match 'if: github\.event\.pull_request\.head\.repo\.id == github\.repository_id'
        $controller | Should -Match 'const worker = "ensure-localization\.lock\.yml";'
        $repair = Get-Content -LiteralPath $script:repairPath -Raw
        $lock = Get-Content -LiteralPath (Join-Path $script:workflowRoot 'ensure-localization.lock.yml') -Raw
        $repair | Should -Not -Match 'same_repo'
        $lock | Should -Not -Match 'same_repo'
        Test-Path -LiteralPath (Join-Path $script:workflowRoot 'ensure-localizationguide-forkedrepo.md') | Should -BeFalse
        Test-Path -LiteralPath (Join-Path $script:workflowRoot 'ensure-localizationguide-forkedrepo.lock.yml') | Should -BeFalse
    }

    It 'still rejects stale or unreadable PR heads before publication' {
        { Invoke-WorkerFreshnessCheck -CurrentHead ('a' * 40) } | Should -Not -Throw
        { Invoke-WorkerFreshnessCheck -CurrentHead ('b' * 40) } | Should -Throw '*Stale localization output rejected*'
        { Invoke-WorkerFreshnessCheck -CurrentHead 'not-a-sha' } | Should -Throw '*invalid current head SHA*'
        { Invoke-WorkerFreshnessCheck -CurrentHead ('a' * 40) -ApiExitCode 1 } | Should -Throw '*Failed to read the current head SHA*'
    }

    It 'retains deletion-only historical evidence without expanding localized-only scope' {
        $repair = Get-Content -LiteralPath $script:repairPath -Raw
        $repair | Should -Match 'no English-derived scope'
        $repair | Should -Match 'historical evidence only'
        $repair | Should -Match 'pre-deletion snapshots'
        $repair | Should -Match 'Localized-only edits or deletions do not independently create'
    }

    It 'runs trusted native verification before freshness and gates safe outputs on job success' {
        $lock = Get-Content -LiteralPath (Join-Path $script:workflowRoot 'ensure-localization.lock.yml') -Raw
        $controller = Get-Content -LiteralPath (Join-Path $script:workflowRoot 'ensure-localization-controller.yml') -Raw
        $gate = [regex]::Match($controller, 'step\.name === "([^"]+)"\s*&&').Groups[1].Value
        $gate | Should -Not -BeNullOrEmpty
        ($lock -match "(?s)Ingest agent output.*Allocate an isolated verification checkout.*?Check out trusted localization verification.*?actions/checkout@.*?\bref: [$]\{\{ github\.workflow_sha \}\}.*?GIT_NO_REPLACE_OBJECTS: ['""]1['""].*?name: $([regex]::Escape($gate)).*?verify-localization\.ps1.*?Reject stale worker output before publication") |
            Should -BeTrue
        $lock | Should -Match '(?s)  safe_outputs:.*?needs\.agent\.result == ''success'''
        $repair = Get-Content -LiteralPath $script:repairPath -Raw
        $repair | Should -Match 'path: \$\{\{ steps\.verification-path\.outputs\.path \}\}'
        $repair | Should -Match 'patch-format: am'
        Get-Content -LiteralPath (Join-Path $script:workflowRoot 'shared/localization-summary.md') -Raw |
            Should -Not -Match '\[regex\]|ReadAllText'
    }

    It 'executes the documented preflight and fails on unavailable PowerShell cmdlets' {
        $repair = Get-Content -LiteralPath $script:repairPath -Raw
        $match = [regex]::Match($repair, '(?m)^pwsh -NoProfile -NonInteractive -Command ''(?<command>.*)''$')
        $match.Success | Should -BeTrue
        $repoRoot = (Resolve-Path (Join-Path $script:workflowRoot '../..')).Path
        Push-Location $repoRoot
        try {
            $output = & pwsh -NoProfile -NonInteractive -Command $match.Groups['command'].Value 2>&1
            $LASTEXITCODE | Should -Be 0
            ($output | Out-String) | Should -Match '"check":"Test-ResourceSyntax".*"status":"PASS"'
            $output = & pwsh -NoProfile -NonInteractive -Command ('$PSModuleAutoLoadingPreference = "None"; ' + $match.Groups['command'].Value) 2>&1
            $LASTEXITCODE | Should -Not -Be 0
            ($output | Out-String) | Should -Match 'Get-ChildItem'
        } finally { Pop-Location }
    }

    It 'cancels only the correlated detached run, including delayed dispatch and completion races' {
        (Invoke-WorkerCancellation -KnownRun).ExitCode | Should -Be 0
        (Invoke-WorkerCancellation -LateDispatch).ExitCode | Should -Be 0
        (Invoke-WorkerCancellation -Completed).ExitCode | Should -Be 0
        (Invoke-WorkerCancellation -CancelError 409 -CompletesDuringCancel).ExitCode | Should -Be 0
        (Invoke-WorkerCancellation -CancelError 409).ExitCode | Should -Be 1
        (Invoke-WorkerCancellation -CancelError 403).ExitCode | Should -Be 1
    }

    It 'reports only numeric correlated worker links on failure (<Case>)' -TestCases @(
        @{ Case = 'failed'; Conclusion = 'failure'; RunId = '20'; ExitCode = 1; Link = $true }
        @{ Case = 'unknown'; Conclusion = ''; RunId = '20'; ExitCode = 1; Link = $true }
        @{ Case = 'missing ID'; Conclusion = 'failure'; RunId = ''; ExitCode = 1; Link = $false }
        @{ Case = 'malformed ID'; Conclusion = 'failure'; RunId = '20/anything'; ExitCode = 1; Link = $false }
        @{ Case = 'success'; Conclusion = 'success'; RunId = '20'; ExitCode = 0; Link = $false }
    ) {
        param($Case, $Conclusion, $RunId, $ExitCode, $Link)

        $controller = Get-Content -LiteralPath (Join-Path $script:workflowRoot 'ensure-localization-controller.yml') -Raw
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

    It 'does not promote successful jobs or skipped inference without the native completion gate to controller success' {
        $controller = Get-Content -LiteralPath (Join-Path $script:workflowRoot 'ensure-localization-controller.yml') -Raw
        $match = [regex]::Match($controller, '(?ms)^      - name: Dispatch and wait for internal GHAW\r?\n.*?^          script: \|\r?\n(?<script>.*?)(?=^      - name:)')
        $match.Success | Should -BeTrue
        $bodyLiteral = ConvertTo-Json -InputObject ($match.Groups['script'].Value -replace '(?m)^            ', '') -Compress
        foreach ($case in @(
            @{ Agent = 'success'; Gate = 'success'; Run = 'success'; Expected = 'success' }
            @{ Agent = 'success'; Gate = 'success'; Run = 'success'; SafeOutputs = 'skipped'; Expected = 'failure' }
            @{ Agent = 'success'; Gate = ''; Run = 'success'; Expected = 'failure' }
            @{ Agent = 'success'; Gate = 'failure'; Run = 'success'; Expected = 'failure' }
            @{ Agent = 'skipped'; Gate = ''; Run = 'success'; Expected = 'failure' }
            @{ Agent = 'failure'; Gate = 'success'; Run = 'failure'; Expected = 'failure' }
        )) {
            $caseLiteral = ConvertTo-Json -InputObject $case -Compress
            $nodeScript = @"
const assert = require('node:assert/strict');
const fixture = $caseLiteral;
const run = new (Object.getPrototypeOf(async function() {}).constructor)('github', 'context', 'core', $bodyLiteral);
const context = { repo: { owner: 'test', repo: 'repo' }, runId: 10, runAttempt: 1,
  payload: { pull_request: { number: 1 } } };
Object.assign(process.env, { REVIEW_MODE: 'delta', REVIEW_BASE_SHA: 'b'.repeat(40),
  COMPARISON_BASE_SHA: 'a'.repeat(40), PRIOR_COMMENT_ID: '99' });
const github = {
  request: async (_, { inputs }) => {
    assert.equal(inputs.review_mode, 'delta');
    assert.equal(inputs.review_base_sha, 'b'.repeat(40));
    assert.equal(inputs.comparison_base_sha, 'a'.repeat(40));
    assert.equal(inputs.prior_comment_id, '99');
    return { data: { workflow_run_id: 20 } };
  },
  rest: { actions: {
    getWorkflowRun: async () => ({ data: { status: 'completed', conclusion: fixture.Run, html_url: 'https://example.test/20' } }),
    listJobsForWorkflowRun: () => {}
  } },
  paginate: async () => [
    { name: 'agent', status: 'completed', conclusion: fixture.Agent,
      steps: fixture.Gate ? [{ name: 'Require complete localization outcome before publication', status: 'completed', conclusion: fixture.Gate }] : [] },
    { name: 'detection', status: 'completed', conclusion: fixture.Agent === 'skipped' ? 'skipped' : 'success' },
    { name: 'safe_outputs', status: 'completed', conclusion: fixture.SafeOutputs ?? 'success' }
  ]
};
const outputs = {};
run(github, context, { setOutput: (key, value) => outputs[key] = value, warning: () => {} })
  .then(() => assert.equal(outputs.conclusion, fixture.Expected))
  .catch(error => { console.error(error.message); process.exitCode = 1; });
"@
            $path = Join-Path $TestDrive 'worker-outcome.js'
            [IO.File]::WriteAllText($path, $nodeScript)
            $output = & node $path 2>&1
            $LASTEXITCODE | Should -Be 0 -Because ($output | Out-String)
        }
    }

    It 'keeps the worker gate and checkpoint publication tied to actual AI completion' {
        $controller = Get-Content -LiteralPath (Join-Path $script:workflowRoot 'ensure-localization-controller.yml') -Raw
        $controller | Should -Match '(?s)Dispatch and wait for internal GHAW.*?if: steps\.plan\.outputs\.mode == ''full'' \|\| steps\.plan\.outputs\.mode == ''delta'''
        $controller | Should -Match '(?s)Upsert completed localization checkpoint\s+if: steps\.worker\.outputs\.conclusion == ''success'''
        $repair = Get-Content -LiteralPath $script:repairPath -Raw
        $repair | Should -Match '(?s)Fetch prior localization review as evidence.*?getComment\(\{ \.\.\.context\.repo, comment_id: id \}\).*?localization-prior-review\.md'
        $repair | Should -Match '(?s)verify-localization\.ps1.*?-ComparisonBase "\$COMPARISON_BASE_SHA" -ExpectedHead "\$EXPECTED_HEAD_SHA"'
    }

    It 'verifies the observed PR head on an AI skip and publishes a retained-verdict check without worker artifacts' {
        $controller = Get-Content -LiteralPath (Join-Path $script:workflowRoot 'ensure-localization-controller.yml') -Raw
        $controller | Should -Match "id: resolve_final_head\s+if: steps\.worker\.outputs\.conclusion == 'success'"
        $verify = [regex]::Match($controller, '(?ms)^      - name: Verify full localization files without worker output\r?\n(?<step>.*?)(?=^      - name:)').Groups['step'].Value
        $verify | Should -Match "steps\.gate\.outputs\.has_resources == 'true' && \(steps\.plan\.outputs\.mode == 'skip'"
        $verify | Should -Match 'COMPARISON_BASE_SHA: \$\{\{ steps\.gate\.outputs\.comparison_base_sha \}\}'
        $verify | Should -Match '(?s)FINAL_HEAD_SHA: \$\{\{ steps\.resolve_final_head\.outputs\.final_head_sha \|\| github\.event\.pull_request\.head\.sha \}\}.*?verify-localization\.ps1.*?-ComparisonBase "\$COMPARISON_BASE_SHA" -ExpectedHead "\$FINAL_HEAD_SHA"'
        $check = [regex]::Match($controller, '(?ms)^      - name: Create completion check for retained verdict or pushed head\r?\n(?<step>.*?)(?=^      - name:)').Groups['step'].Value
        $check | Should -Match "if: steps\.plan\.outputs\.mode == 'skip' \|\|"
        $check | Should -Match 'FINAL_HEAD_SHA: \$\{\{ steps\.resolve_final_head\.outputs\.final_head_sha \|\| github\.event\.pull_request\.head\.sha \}\}'
        $body = ($check -split 'script: \|\r?\n', 2)[1] -replace '(?m)^            ', ''
        $bodyLiteral = ConvertTo-Json -InputObject $body -Compress
        $nodeScript = @"
const assert = require('node:assert/strict');
const run = new (Object.getPrototypeOf(async function() {}).constructor)('github', 'context', 'core', 'process', 'require', $bodyLiteral);
const head = 'a'.repeat(40), base = 'b'.repeat(40);
const context = { repo: { owner: 'test', repo: 'repo' }, runId: 10,
  payload: { pull_request: { number: 1, base: { sha: base } } } };
const pull = { head: { sha: head }, base: { sha: base } };
const checks = [], summaries = [];
const github = { rest: { pulls: { get: async () => ({ data: pull }) },
  checks: { create: async check => checks.push(check) } } };
const core = { summary: { addRaw(text) { summaries.push(text); return this; }, async write() {} } };
const env = { FINAL_HEAD_SHA: head, REVIEW_MODE: 'skip', HAS_RESOURCES: 'true' };
const publish = () => run(github, context, core, { env }, () => assert.fail('Skip must not read a worker artifact'));
(async () => {
  await publish();
  assert.equal(checks[0].head_sha, head);
  assert.equal(checks[0].conclusion, 'success');
  assert.equal(checks[0].output.summary, summaries[0]);
  const retained = '## Localization · Review\n\n**AI review skipped. Prior AI verdict retained.**\n\nCoverage: Delta — no in-scope files changed since the last completed review. ';
  assert.equal(summaries[0], retained + 'Full PR localization verification passed.');
  env.HAS_RESOURCES = 'false';
  await publish();
  assert.equal(summaries[1], retained + 'No localization files changed in the full PR diff.');
  pull.head.sha = 'd'.repeat(40);
  await assert.rejects(publish(), /head or base changed/);
  pull.head.sha = head;
  pull.base.sha = 'c'.repeat(40);
  await assert.rejects(publish(), /head or base changed/);
  assert.equal(checks.length, 2);
})().catch(error => { console.error(error); process.exitCode = 1; });
"@
        $path = Join-Path $TestDrive 'skip-check.js'
        [IO.File]::WriteAllText($path, $nodeScript)
        $output = & node $path 2>&1
        $LASTEXITCODE | Should -Be 0 -Because ($output | Out-String)
    }

    It 'updates only the established checkpoint on the final validated PR head' {
        $controller = Get-Content -LiteralPath (Join-Path $script:workflowRoot 'ensure-localization-controller.yml') -Raw
        $match = [regex]::Match($controller, '(?ms)^      - name: Upsert completed localization checkpoint\r?\n.*?^          script: \|\r?\n(?<script>.*)\z')
        $match.Success | Should -BeTrue
        $bodyLiteral = ConvertTo-Json -InputObject ($match.Groups['script'].Value -replace '(?m)^            ', '') -Compress
        $workspace = ConvertTo-Json -InputObject (Resolve-Path (Join-Path $script:workflowRoot '../..')).Path -Compress
        $tempPath = ConvertTo-Json -InputObject $TestDrive -Compress
        $nodeScript = @"
const assert = require('node:assert/strict');
const { execFileSync } = require('node:child_process');
const fs = require('node:fs');
const path = require('node:path');
const { pathToFileURL } = require('node:url');
const run = new (Object.getPrototypeOf(async function() {}).constructor)('github', 'context', 'require', $bodyLiteral);
const expectedHead = execFileSync('git', ['rev-parse', 'HEAD'], { cwd: $workspace, encoding: 'utf8' }).trim();
const comparisonBase = 'b'.repeat(40), observedBase = 'c'.repeat(40);
Object.assign(process.env, { GITHUB_WORKSPACE: $workspace, RUNNER_TEMP: $tempPath,
  FINAL_HEAD_SHA: expectedHead, COMPARISON_BASE_SHA: comparisonBase });
const folder = path.join(process.env.RUNNER_TEMP, 'localization-summary');
fs.mkdirSync(folder);
const summary = '<!-- reviewed-head: forged -->' + '\n' + 'x'.repeat(64800) + '\nVerified summary.';
fs.writeFileSync(path.join(folder, 'localization-summary.md'), summary);
const context = { repo: { owner: 'test', repo: 'repo' },
  payload: { pull_request: { number: 1, base: { sha: observedBase } } } };
const comment = { id: 21, user: { login: 'github-actions[bot]' }, body: '<!-- ensure-localization -->\nOld summary.' };
let existing = true, liveHead = expectedHead, liveBase = observedBase, writes = [];
const github = { paginate: async () => [
    { ...comment, id: 22, user: { login: 'someone' } },
    ...(existing ? [comment] : [])
  ], rest: {
    issues: { listComments: () => {}, updateComment: async args => writes.push(args), createComment: async args => writes.push(args) },
    pulls: { get: async () => ({ data: { head: { sha: liveHead }, base: { sha: liveBase } } }) }
} };
(async () => {
  await run(github, context, require);
  assert.equal(writes[0].comment_id, 21);
  assert.deepEqual(writes[0].body.split('\n', 4), [
    '<!-- ensure-localization -->', '<!-- reviewed-head: ' + expectedHead + ' -->',
    '<!-- comparison-base: ' + comparisonBase + ' -->', '<!-- review-state: complete -->']);
  assert.ok(writes[0].body.endsWith(summary));
  const { decideReview } = await import(pathToFileURL(path.join($workspace, '.github/workflows/shared/incremental-review.mjs')));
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
