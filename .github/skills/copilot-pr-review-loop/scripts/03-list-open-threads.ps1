<#
.SYNOPSIS
    List unresolved review threads on a pull request (all reviewers).

.DESCRIPTION
    Fetches review threads via GraphQL (paginated) and prints every
    thread that is still `isResolved: false`. Threads from all reviewers
    (Copilot, humans, other bots) are included; the triage step decides
    what to do with each.

    Each thread's `comments(first:1)` is the originating review comment
    — that's where `path`, `line`, and `body` come from. Reply chains
    on the same thread are intentionally not surfaced here; this script
    is the input to triage, not to reading conversation history.

.PARAMETER Owner
    Optional; auto-resolved from `gh repo view`.

.PARAMETER Repo
    Optional; auto-resolved from `gh repo view`.
.PARAMETER PrNumber                  The pull request number.

.EXAMPLE
    pwsh 03-list-open-threads.ps1 -PrNumber 122

.PARAMETER MaxBodyLength
    Cap the `Body` column at this many characters (default 500; pass 0 to
    disable). Long Copilot comments otherwise dominate stdout and slow
    triage; truncated bodies are suffixed with `…`.

.PARAMETER MetadataOnly
    Omit comment bodies from the API query. Use for gh-aw inventory before
    fetching only roots from verified, permitted review sources.

.PARAMETER IncludeResolved
    Include resolved threads in the inventory so their prior disposition
    can be checked for a current finding.
#>
[CmdletBinding()]
param(
    [string]$Owner,
    [string]$Repo,

    [Parameter(Mandatory = $true)]
    [int]$PrNumber,

    [ValidateRange(0, 100000)]
    [int]$MaxBodyLength = 500,

    [switch]$MetadataOnly,
    [switch]$IncludeResolved
)

$ErrorActionPreference = 'Stop'
. "$PSScriptRoot/_lib.ps1"

$coords = Resolve-RepoCoords -Owner $Owner -Repo $Repo
$Owner = $coords.Owner
$Repo  = $coords.Repo

$query = @'
query($owner: String!, $repo: String!, $pr: Int!, $after: String, $readBody: Boolean!) {
  repository(owner: $owner, name: $repo) {
    pullRequest(number: $pr) {
      reviewThreads(first: 100, after: $after) {
        pageInfo {
          endCursor
          hasNextPage
        }
        nodes {
          id
          isResolved
          isOutdated
          comments(first: 1) {
            nodes {
              id
              author { login }
              body @include(if: $readBody)
              pullRequestReview { id }
              path
              line
              createdAt
            }
          }
        }
      }
    }
  }
}
'@

$all = @()
$after = $null
$readBody = if ($MetadataOnly) { 'false' } else { 'true' }
do {
    $ghArgs = @('-f', "query=$query", '-f', "owner=$Owner", '-f', "repo=$Repo", '-F', "pr=$PrNumber", '-F', "readBody=$readBody")
    if ($after) { $ghArgs += @('-f', "after=$after") }

    $data = Invoke-GhGraphQL -GhArgs $ghArgs -Context "list threads for $Owner/$Repo PR #$PrNumber"
    $page = $data.data.repository.pullRequest.reviewThreads
    if (-not $page -or $null -eq $page.nodes -or $null -eq $page.pageInfo.hasNextPage -or
        ($page.pageInfo.hasNextPage -and (-not $page.pageInfo.endCursor -or $page.pageInfo.endCursor -eq $after))) {
        throw "Incomplete review thread inventory for $Owner/$Repo PR #$PrNumber."
    }
    $all += $page.nodes
    $after = $page.pageInfo.endCursor
} while ($page.pageInfo.hasNextPage)

$threads = $all

$open = $threads | Where-Object { $IncludeResolved -or -not $_.isResolved }

if (-not $open) {
    if ($IncludeResolved) { Write-Output 'No review threads.' } else { Write-Output 'No open threads.' }
    return
}

foreach ($t in $open) {
    $c = if ($t.comments -and $t.comments.nodes -and $t.comments.nodes.Count -gt 0) { $t.comments.nodes[0] } else { $null }
    if (-not $t.id -or -not $c.id) {
        throw "Missing review thread or root ID for $Owner/$Repo PR #$PrNumber."
    }
    $body = if (-not $MetadataOnly) { $c.body -replace "`r?`n", ' ' } else { '' }
    if ($MaxBodyLength -gt 0 -and $body.Length -gt $MaxBodyLength) {
        $body = $body.Substring(0, $MaxBodyLength) + '…'
    }
    $path = if ($null -ne $c.line) { "$($c.path):$($c.line)" } else { $c.path }
    $author = if ($c.author -and $c.author.login) { $c.author.login } else { '(deleted)' }
    [pscustomobject]@{
        ThreadId   = $t.id
        RootId     = $c.id
        ReviewId   = $c.pullRequestReview.id
        IsResolved = $t.isResolved
        IsOutdated = $t.isOutdated
        Author     = $author
        Path       = $path
        CreatedAt  = $c.createdAt
        Body       = $body
    }
}
