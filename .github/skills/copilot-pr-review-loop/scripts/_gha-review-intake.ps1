# Copyright (c) Microsoft Corporation.
# Licensed under the MIT license.

# Read-only predicates for evidence collected as described in references/gh-aw-intake.md.
$GhaReviewPublishers = @{
    'ghaw-pr-architecture-design' = '.github/workflows/ghaw-pr-architecture-design.lock.yml'
    'ghaw-pr-accessibility'       = '.github/workflows/ghaw-pr-accessibility.lock.yml'
    'ghaw-pr-performance'         = '.github/workflows/ghaw-pr-performance-controller.yml'
    'ensure-localization'        = '.github/workflows/ghaw-pr-localization-controller.yml'
    'ghaw-pr-globalization'       = '.github/workflows/ghaw-pr-globalization.lock.yml'
}

function Test-GhaCurrentPublication {
    param($Snapshot, $Evidence)

    return ($Evidence.Workflow -cin $GhaReviewPublishers.Keys -and
        $Evidence.WorkflowPath -ceq $GhaReviewPublishers[$Evidence.Workflow] -and
        $Snapshot.Repository -cmatch '^[A-Za-z0-9._-]+/[A-Za-z0-9._-]+$' -and
        $Evidence.Repository -ieq $Snapshot.Repository -and
        [string]$Snapshot.PrNumber -cmatch '^[1-9][0-9]*$' -and $Evidence.PrNumber -eq $Snapshot.PrNumber -and
        [string]$Evidence.RunId -cmatch '^[1-9][0-9]*$' -and
        [string]$Evidence.Attempt -cmatch '^[1-9][0-9]*$' -and
        $Evidence.Conclusion -ceq 'success' -and
        $Evidence.Delivery -cin @('complete', 'retained') -and
        $Snapshot.Head -cmatch '^[0-9a-f]{40}$' -and $Evidence.PublicationHead -ceq $Snapshot.Head -and
        $Snapshot.ObservedBase -cmatch '^[0-9a-f]{40}$' -and $Evidence.ObservedBase -ceq $Snapshot.ObservedBase -and
        $Snapshot.ComparisonBase -cmatch '^[0-9a-f]{40}$' -and $Evidence.ComparisonBase -ceq $Snapshot.ComparisonBase)
}

function Test-GhaNativeReview {
    param($Snapshot, $Evidence, $Review)

    # Do not read the body of an unrecognized, unbound, or manual publisher.
    if (-not (Test-GhaCurrentPublication $Snapshot $Evidence) -or
        $Review.Author -cnotin @('github-actions[bot]', 'github-actions') -or
        $Review.State -cne 'COMMENTED' -or
        -not $Review.Id -or $Review.Id -cne $Evidence.NativeReviewId -or
        -not $Review.Version -or $Review.Version -cne $Evidence.NativeReviewVersion -or
        $Review.Commit -cne $Evidence.ReportHead -or
        $Evidence.ReportHead -cnotmatch '^[0-9a-f]{40}$' -or
        $Evidence.ReportObservedBase -cnotmatch '^[0-9a-f]{40}$' -or
        $Evidence.ReportComparisonBase -cnotmatch '^[0-9a-f]{40}$' -or
        $Evidence.ReportRunId -cnotmatch '^[1-9][0-9]*$' -or
        $Evidence.ReportAttempt -cnotmatch '^[1-9][0-9]*$' -or
        ($Evidence.Delivery -ceq 'complete' -and (
            $Evidence.ReportRunId -ne $Evidence.RunId -or $Evidence.ReportAttempt -ne $Evidence.Attempt -or
            $Evidence.ReportHead -cne $Snapshot.Head -or $Evidence.ReportObservedBase -cne $Snapshot.ObservedBase -or
            $Evidence.ReportComparisonBase -cne $Snapshot.ComparisonBase))) {
        return $false
    }

    $lines = $Review.Body -split '\r?\n'
    if ($Evidence.Workflow -ceq 'ghaw-pr-globalization') {
        return ($Evidence.Delivery -ceq 'complete' -and $lines.Length -ge 5 -and
            $lines[0] -ceq '<!-- ghaw-pr-globalization -->' -and
            $lines[1] -ceq "<!-- reviewed-head: $($Evidence.ReportHead) -->" -and
            $lines[2] -ceq "<!-- comparison-base: $($Evidence.ReportComparisonBase) -->" -and
            $lines[3] -ceq '<!-- review-state: complete -->' -and
            $lines[4] -ceq "<!-- gh-aw-review-run: $($Evidence.ReportRunId):$($Evidence.ReportAttempt) -->")
    }

    $marker = '<!-- gh-aw-native-review:{0}:{1}:{2}:{3} -->' -f
        $Evidence.Workflow, $Evidence.ReportRunId, $Evidence.ReportHead, $Evidence.ReportObservedBase
    $runLink = '[Workflow run](https://github.com/{0}/actions/runs/{1}/attempts/{2})' -f
        $Snapshot.Repository, $Evidence.ReportRunId, $Evidence.ReportAttempt
    return ($lines.Length -ge 7 -and $lines[0] -ceq $marker -and
        $lines[1] -cmatch '^<!-- gh-aw-native-report:[0-9a-f]{64} -->$' -and
        $lines[2] -ceq "<!-- $($Evidence.Workflow) -->" -and
        $lines[3] -ceq "<!-- reviewed-head: $($Evidence.ReportHead) -->" -and
        $lines[4] -ceq "<!-- comparison-base: $($Evidence.ReportComparisonBase) -->" -and
        $lines[5] -ceq '<!-- review-state: complete -->' -and $lines[-1] -ceq $runLink)
}

function Test-GhaNativeRoot {
    param($Snapshot, $OriginEvidence, $OriginReview, $Root, [string]$FindingId)

    if ($OriginEvidence.Workflow -ceq 'ghaw-pr-globalization' -or
        -not (Test-GhaNativeReview $Snapshot $OriginEvidence $OriginReview) -or
        $Root.Author -cnotin @('github-actions[bot]', 'github-actions') -or
        $Root.ReviewId -cne $OriginReview.Id -or $Root.InReplyToId -or
        $FindingId -cnotmatch '^[a-z0-9][a-z0-9-]{0,95}$') {
        return $false
    }

    $lines = $Root.Body -split '\r?\n'
    $marker = '<!-- gh-aw-review-thread:{0}:{1} -->' -f $OriginEvidence.Workflow, $FindingId
    $snapshotMarker = '<!-- reviewed-head: {0}; observed-base: {1} -->' -f
        $OriginEvidence.ReportHead, $OriginEvidence.ReportObservedBase
    $runLink = '[Workflow run](https://github.com/{0}/actions/runs/{1}/attempts/{2})' -f
        $Snapshot.Repository, $OriginEvidence.ReportRunId, $OriginEvidence.ReportAttempt
    return ($lines.Length -ge 3 -and $lines[0] -ceq $marker -and
        $lines[-3] -ceq $snapshotMarker -and $lines[-1] -ceq $runLink)
}

function Test-GhaCheckpoint {
    param($Snapshot, $Evidence, $Comment)

    if (-not (Test-GhaCurrentPublication $Snapshot $Evidence) -or
        $Evidence.Workflow -ceq 'ghaw-pr-globalization' -or
        $Comment.Author -cnotin @('github-actions[bot]', 'github-actions') -or
        [string]$Comment.Id -cnotmatch '^[1-9][0-9]*$' -or $Comment.Id -ne $Evidence.CheckpointId -or
        -not $Comment.Version -or $Comment.Version -cne $Evidence.CheckpointVersion -or
        $Evidence.ReportHead -cnotmatch '^[0-9a-f]{40}$' -or
        $Evidence.ReportComparisonBase -cne $Snapshot.ComparisonBase -or
        $Evidence.ReportRunId -cnotmatch '^[1-9][0-9]*$' -or
        $Evidence.ReportAttempt -cnotmatch '^[1-9][0-9]*$' -or
        ($Evidence.Delivery -ceq 'complete' -and (
            $Evidence.ReportRunId -ne $Evidence.RunId -or $Evidence.ReportAttempt -ne $Evidence.Attempt -or
            $Evidence.ReportHead -cne $Snapshot.Head))) {
        return $false
    }

    $lines = $Comment.Body -split '\r?\n'
    $runMarker = if ($Evidence.Workflow -ceq 'ghaw-pr-performance') {
        "<!-- ghaw-pr-performance-run:$($Evidence.ReportRunId):$($Evidence.ReportAttempt) -->"
    } else {
        "<!-- gh-aw-review-run: $($Evidence.ReportRunId):$($Evidence.ReportAttempt) -->"
    }
    return ($lines.Length -ge 5 -and $lines[0] -ceq "<!-- $($Evidence.Workflow) -->" -and
        $lines[1] -ceq "<!-- reviewed-head: $($Evidence.ReportHead) -->" -and
        $lines[2] -ceq "<!-- comparison-base: $($Evidence.ReportComparisonBase) -->" -and
        $lines[3] -ceq '<!-- review-state: complete -->' -and $lines[4] -ceq $runMarker)
}
