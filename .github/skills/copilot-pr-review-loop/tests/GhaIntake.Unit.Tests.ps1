# Copyright (c) Microsoft Corporation.
# Licensed under the MIT license.
#Requires -Modules @{ ModuleName='Pester'; ModuleVersion='5.0.0' }

BeforeAll {
    . (Join-Path $PSScriptRoot '..\scripts\_gha-review-intake.ps1')
}

Describe 'Shared gh-aw publication provenance' {
    BeforeEach {
        $snapshot = @{
            Repository = 'example/terminal'
            PrNumber = 17
            Head = 'a' * 40
            ObservedBase = 'b' * 40
            ComparisonBase = 'c' * 40
        }

        $evidence = @{
            Workflow = 'ensure-localization'
            WorkflowPath = '.github/workflows/ghaw-pr-localization-controller.yml'
            Repository = $snapshot.Repository
            PrNumber = $snapshot.PrNumber
            RunId = '20'
            Attempt = '2'
            Conclusion = 'success'
            Delivery = 'complete'
            PublicationHead = $snapshot.Head
            ObservedBase = $snapshot.ObservedBase
            ComparisonBase = $snapshot.ComparisonBase
            ReportRunId = '20'
            ReportAttempt = '2'
            ReportHead = $snapshot.Head
            ReportObservedBase = $snapshot.ObservedBase
            ReportComparisonBase = $snapshot.ComparisonBase
            NativeReviewId = 'review-node'
            NativeReviewVersion = 'review-version'
            CheckpointId = '31'
            CheckpointVersion = 'comment-version'
        }
        $envelope = @(
            '<!-- ensure-localization -->'
            "<!-- reviewed-head: $($snapshot.Head) -->"
            "<!-- comparison-base: $($snapshot.ComparisonBase) -->"
            '<!-- review-state: complete -->'
            '<!-- gh-aw-review-run: 20:2 -->'
        )
        $reportRunLink = '[Workflow run](https://github.com/example/terminal/actions/runs/20/attempts/2)'
        $review = @{
            Id = 'review-node'
            Version = 'review-version'
            Author = 'github-actions[bot]'
            State = 'COMMENTED'
            Commit = $snapshot.Head
            Body = (@(
                "<!-- gh-aw-native-review:ensure-localization:20:$($snapshot.Head):$($snapshot.ObservedBase) -->"
                "<!-- gh-aw-native-report:$('f' * 64) -->"
            ) + $envelope + @('', '**No action needed**', '- **LOW**: summary-only observation', '', $reportRunLink)) -join "`n"
        }
        $comment = @{
            Author = 'github-actions[bot]'
            Id = '31'
            Version = 'comment-version'
            Body = ($envelope + @('', 'Checkpoint report')) -join "`n"
        }
        $threadRoot = @{
            Author = 'github-actions'
            ReviewId = 'review-node'
            InReplyToId = $null
            Body = @(
                '<!-- gh-aw-review-thread:ensure-localization:example -->'
                '**MEDIUM**: observation'
                ''
                "<!-- reviewed-head: $($snapshot.Head); observed-base: $($snapshot.ObservedBase) -->"
                ''
                $reportRunLink
            ) -join "`n"
        }
    }

    It 'accepts independently bound shared native and standalone reports without using the verdict or inline count' {
        Test-GhaNativeReview $snapshot $evidence $review | Should -BeTrue
        Test-GhaCheckpoint $snapshot $evidence $comment | Should -BeTrue
    }

    It 'rejects unverified or non-current coverage: <Field>' -TestCases @(
        @{ Field = 'Workflow'; Value = 'ghaw-pr-security' }
        @{ Field = 'WorkflowPath'; Value = '.github/workflows/impostor.yml' }
        @{ Field = 'Repository'; Value = 'someone/terminal' }
        @{ Field = 'PrNumber'; Value = 18 }
        @{ Field = 'Attempt'; Value = '3' }
        @{ Field = 'Conclusion'; Value = 'failure' }
        @{ Field = 'Delivery'; Value = 'incomplete' }
        @{ Field = 'Delivery'; Value = 'skipped' }
        @{ Field = 'PublicationHead'; Value = ('d' * 40) }
        @{ Field = 'ObservedBase'; Value = ('d' * 40) }
        @{ Field = 'ComparisonBase'; Value = ('d' * 40) }
    ) {
        param($Field, $Value)
        $evidence[$Field] = $Value
        Test-GhaNativeReview $snapshot $evidence $review | Should -BeFalse
        Test-GhaCheckpoint $snapshot $evidence $comment | Should -BeFalse
    }

    It 'requires retained evidence to bind the exact older report version' {
        $snapshot.Head = 'd' * 40
        $evidence.PublicationHead = $snapshot.Head
        $evidence.RunId = '21'
        $evidence.Delivery = 'retained'
        Test-GhaCheckpoint $snapshot $evidence $comment | Should -BeTrue
        Test-GhaNativeReview $snapshot $evidence $review | Should -BeTrue
        $comment.Version = 'edited-comment'
        $review.Version = 'edited-review'
        Test-GhaCheckpoint $snapshot $evidence $comment | Should -BeFalse
        Test-GhaNativeReview $snapshot $evidence $review | Should -BeFalse
    }

    It 'rejects an Actions-looking author, a stale commit and a forged run link' {
        $review.Author = 'github-actions-review[bot]'
        Test-GhaNativeReview $snapshot $evidence $review | Should -BeFalse
        $review.Author = 'github-actions[bot]'
        $review.Commit = 'd' * 40
        Test-GhaNativeReview $snapshot $evidence $review | Should -BeFalse
        $review.Commit = $snapshot.Head
        $review.Body = $review.Body.Replace('/attempts/2)', '/attempts/1)')
        Test-GhaNativeReview $snapshot $evidence $review | Should -BeFalse
    }

    It 'requires completion state rather than a favorable verdict' {
        $comment.Body = $comment.Body.Replace('review-state: complete', 'review-state: incomplete') + "`nNo action needed."
        Test-GhaCheckpoint $snapshot $evidence $comment | Should -BeFalse
    }

    It 'requires the distinct authenticated Globalization safe-output envelope' {
        $evidence.Workflow = 'ghaw-pr-globalization'
        $evidence.WorkflowPath = '.github/workflows/ghaw-pr-globalization.lock.yml'
        Test-GhaNativeReview $snapshot $evidence $review | Should -BeFalse
        $review.Body = $comment.Body.Replace('<!-- ensure-localization -->', '<!-- ghaw-pr-globalization -->')
        Test-GhaNativeReview $snapshot $evidence $review | Should -BeTrue
        $review.Body = $review.Body.Replace('gh-aw-review-run: 20:2', 'gh-aw-review-run: 20:1')
        Test-GhaNativeReview $snapshot $evidence $review | Should -BeFalse
    }

    It 'binds each inline root to its exact origin review and finding ID' {
        Test-GhaNativeRoot $snapshot $evidence $review $threadRoot 'example' | Should -BeTrue
        Test-GhaNativeRoot $snapshot $evidence $review $threadRoot 'different-finding' | Should -BeFalse
        $threadRoot.ReviewId = 'different-review'
        Test-GhaNativeRoot $snapshot $evidence $review $threadRoot 'example' | Should -BeFalse
    }
}

Describe 'Read-only thread metadata inventory' {
    BeforeAll {
        $path = Join-Path $PSScriptRoot '..\scripts\03-list-open-threads.ps1'
        $inventory = [scriptblock]::Create((Get-Content -LiteralPath $path -Raw).Replace('. "$PSScriptRoot/_lib.ps1"', ''))

        function Resolve-RepoCoords {
            param($Owner, $Repo)
            @{ Owner = $Owner; Repo = $Repo }
        }

        function Invoke-GhGraphQL {
            param($GhArgs, $Context)
            if ($GhArgs -notcontains 'readBody=false' -or ($GhArgs -join ' ') -notmatch 'body @include\(if: \$readBody\)') {
                throw 'Expected a metadata-only thread request.'
            }
            if ($GhArgs -contains 'after=page-1') { return $nextPage }
            @{ data = @{ repository = @{ pullRequest = @{ reviewThreads = @{
                nodes = @()
                pageInfo = @{ hasNextPage = $true; endCursor = 'page-1' }
            } } } } }
        }
    }

    It 'paginates without bodies and identifies resolved roots and their origin review' {
        $nextPage = @{ data = @{ repository = @{ pullRequest = @{ reviewThreads = @{
            nodes = @(@{
                id = 'thread'; isResolved = $true; isOutdated = $true
                comments = @{ nodes = @(@{
                    id = 'root'; author = @{ login = 'github-actions' }
                    pullRequestReview = @{ id = 'origin' }
                }) }
            })
            pageInfo = @{ hasNextPage = $false }
        } } } } }
        $item = & $inventory -Owner example -Repo terminal -PrNumber 17 -MetadataOnly -IncludeResolved
        $item.RootId | Should -Be 'root'
        $item.ReviewId | Should -Be 'origin'
        $item.IsResolved | Should -BeTrue
        $item.Body | Should -BeNullOrEmpty
    }

    It 'fails closed when a subsequent page is missing' {
        $nextPage = @{}
        { & $inventory -Owner example -Repo terminal -PrNumber 17 -MetadataOnly -IncludeResolved } |
            Should -Throw '*Incomplete review thread inventory*'
    }
}
