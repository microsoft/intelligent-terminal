# Architecture and design PR review

The workflow reviews relevant or uncertain same-repository PRs using the architecture
reviewer/skill, read-only Git inspection and native gh-aw comment
publication with threat detection. It provides advice, not approval or repairs.
Trusted default-branch code runs after `PR CI` succeeds for the live PR head.
The CI actor must have `admin`, `maintainer`, or `write` access. Fork PRs and
drafts are excluded. A green no-build run is enough for this source review;
it does not indicate that native jobs ran.

## Admission before inference

The [controller](../../.github/workflows/ghaw-pr-architecture-design-controller.yml)
receives completed PR CI runs without filtering topic branch names. It
serializes by source branch and calls the compiled worker at the same trusted
revision. The worker checks the caller identity and validates the live PR and
CI attempt before inference. Only the worker's activation and conclusion
jobs receive OIDC authority; conclusion does not write Issues.

Admission uses immutable Git paths (including both rename sides); a material
change can be one line. Proven unrelated community/support text alone is
skipped. A valid prior checkpoint is retained on an unrelated delta; uncertain
changes receive source review. Exact-head CI supplies file and documented
area counts as routing context, never a dependency graph or design verdict.

The counting exclusions are:

- Root `dep`, `oss`, `vendor`, `node_modules` and `Generated Files` trees.
- Dependency locks: `Cargo.lock`, `package-lock.json`, `npm-shrinkwrap.json`,
  `yarn.lock`, `pnpm-lock.yaml` and `packages.lock.json`.
- Compiler-owned `.github/workflows/*.lock.yml`, not workflow Markdown.

Other source, tests, settings, project files, agents, skills and documentation
count. Exclusions affect counting only, never research scope. A reported rename
counts once and remains relevant if either path is not excluded. Deletions
contribute their deleted lines; binary files contribute a file and GitHub's
reported line counts.

The helper checks the returned file count against PR metadata and rejects
incomplete results, invalid counts and API errors. GitHub caps this endpoint at
3,000 files; API size counts are optional, not part of admission. The immutable
Git comparison remains the source-review input.

## Research and delivery

The agent defines the architect role; the skill owns the goal, source-led
research method and report contract. The workflow supplies the PR, revisions,
tools and authorized result destination. Local invocation returns Markdown
unless the caller authorizes another destination.

As in Accessibility Review, trusted workflow code stays checked out and a
trusted runner step fetches the PR commits separately. It fetches only the two
exact review revisions, at depth one. Standard Git commands write the patch
and materialize both source trees in an isolated, read-only mount. The reviewer
uses ordinary file reads and search, including for unchanged callers. Neither
tree replaces the trusted working directory. There is no custom reader,
evidence server or model shell.

Missing required evidence is reported with the native incomplete signal rather
than a PR comment. The publication check fails an incomplete or missing report.

The helper verifies live PR state, repositories, refs and revisions around
admission. After detection and artifact setup, the same validator checks again
immediately before native publication. Validation or detection failure prevents
the comment. CI completions are serialized by source branch; a superseded
completion cannot admit an older head.

The publisher places `## Architecture and design · Review (Full)` or
`(Delta)` after the checkpoint lines, before the agent's verdict. It rejects
safe-output ingestion errors even if a comment survived. The workflow
requests one snapshot-labelled Markdown comment with immutable
source citations. GitHub offers no atomic head-SHA precondition for comment
creation: a change after the final check can still leave a clearly labelled
historical report. No absolute freshness or regression guarantee is implied.
Hosted authorization, tool startup, inference, detection and publication still
require end-to-end execution evidence; compilation and local tests are not that.

## Local validation

```powershell
node --test .github\scripts\ghaw-pr-architecture-design\tests\*.test.mjs
gh aw compile ghaw-pr-architecture-design --strict --no-check-update --show-all
markdownlint -c .github\linters\.markdown-lint.yml .github\agents\architecture-design.agent.md .github\skills\architecture-design-review\SKILL.md doc\ghaw\ghaw-pr-architecture-design.md
actionlint -shellcheck= -pyflakes= `
    -ignore 'unknown permission scope "copilot-requests"' `
    -ignore 'unexpected key "queue" for "concurrency" section' `
    -ignore 'unexpected key "cache-mode"' `
    -ignore 'property "workflow_(ref|sha|repository|file_path)" is not defined' `
    .github\workflows\ghaw-pr-architecture-design-controller.yml `
    .github\workflows\ghaw-pr-architecture-design.lock.yml
```

Compiler v1.4.8 emits the lock; never hand-edit it. The `workflow_run` branch
filter refers to the source branch, not the PR target. Admission checks the
live default target instead. Actionlint v1.7.12 predates some emitted Actions
syntax, including the `job.workflow_*` fields and `cache-mode`.
Shellcheck and pyflakes are not run by the command above.

References: [GitHub tools](https://github.github.com/gh-aw/reference/github-tools/),
[safe outputs](https://github.github.com/gh-aw/reference/safe-outputs/),
[changed-file API limits](https://docs.github.com/en/rest/pulls/pulls#list-pull-requests-files).
