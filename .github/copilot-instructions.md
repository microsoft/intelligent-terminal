# Copilot for Intelligent Terminal

Use [AGENTS.md](../AGENTS.md) for the shared architecture, build, test and
deployment rules. Read it if it is not already in context. Apply the nested
`AGENTS.md` and file-specific instructions for the paths you change.

## Working in this checkout

- Start with the requested behavior, its owner and the nearest relevant test.
  Check local changes before editing. Use the checkout, not a remote branch,
  to verify symbols, defaults and build outputs.
- Batch independent lookups. Follow a single call path directly; split work
  only when the parts are independent. Never race builds, deployments or UI
  tests that share outputs or desktop state.
- Keep changes scoped. Run the smallest check that exercises the change,
  then the required checks for that area. Report blockers and distinguish
  compiled, tested and observed behavior. Do not build the app for prose edits.

## Task-specific instructions

- Before creating or updating a PR title, body, comment or supporting evidence,
  follow [PR authoring](instructions/pull-requests.instructions.md).
- Only when asked to clean up a merged PR's worktree, read
  [post-merge cleanup](instructions/post-merge-cleanup.instructions.md)
  **before** stopping processes or removing packages, worktrees or branches.
- For Azure tasks, use Azure tools. Invoke `azmcp_bestpractices_get` first;
  if unavailable, ask the user to enable it.
