# Copilot for Intelligent Terminal

Use [AGENTS.md](../AGENTS.md#build-and-validation) for ready-to-run commands
and project conventions. Read it if not already loaded. Apply the nested
`AGENTS.md` and file-specific rules for the paths you change.

- Keep razzle and MSBuild in one CMD process. Use TAEF, not VSTest.
  Never kill processes by name, stop the current host or uninstall Dev.
- Run focused checks first, then the required checks for that area.
  Distinguish build, test and deployed behavior. Do not run concurrent
  builds or UI tests that share outputs or desktop state.

## Task-specific instructions

- Before creating or updating a PR title, body, comment or supporting evidence,
  follow [PR authoring](instructions/pull-requests.instructions.md).
- Only when asked to clean up a merged PR's worktree, read
  [post-merge cleanup](instructions/post-merge-cleanup.instructions.md)
  **before** stopping processes or removing packages, worktrees or branches.
- For Azure tasks, use Azure tools. Invoke `azmcp_bestpractices_get` first;
  if unavailable, ask the user to enable it.
