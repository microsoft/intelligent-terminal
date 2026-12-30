---
description: 'Uninstall packages registered from a completed PR worktree, then remove that worktree and its local branch.'
applyTo: '**'
---

# Post-merge cleanup

Use this procedure when the user requests removal of a completed PR worktree. A request to reclaim build space alone leaves worktrees and branches intact.

## Verify the target before removal

Confirm the official PR is merged and match its work to the exact linked checkout, branch and HEAD in `git worktree list --porcelain`. For a squash merge, verify the reviewed content rather than relying on commit ancestry. Stop if the checkout is active, locked, contains another worktree or has work outside the merged change.

Inspect local changes, untracked and ignored files, and any submodule work. Classify the completed task's generated logs, build outputs and branch records as disposable. Leave all files in place until the package checks below succeed. Stop if any unpublished work or personal data would be lost.

## Release disposable packages

Use `Get-AppxPackage` to match `InstallLocation` to the exact checkout or a child directory using a full directory boundary. Leave unrelated packages untouched. If the user's regular installation depends on the checkout, or removing a package could lose personal settings or sessions, stop and report the dependency.

Before removal, record which enabled agent hooks and `wt-local` sources belong to the disposable packages. For each verified disposable test package, close its matching apps and run `Remove-AppxPackage` with its exact `PackageFullName`. Confirm removal before deleting the backing checkout. If package discovery or removal fails, leave the worktree intact.

## Restore official agent hooks

After all targeted Dev/test packages are gone, restore affected hooks once, before deleting the checkout. Skip hook-neutral tests. Resolve `wta.exe` from the `InstallLocation` of the current user's `Microsoft.IntelligentTerminal_8wekyb3d8bbwe` package via `Get-AppxPackage`, never from `PATH` or the checkout.

With official Sessions enabled, launch the registered official package using the same agent profiles as before removal. Let its background startup worker restore from its saved cleanup state. Do not substitute `hooks install`: a successful command can skip a disabled entry, including one left by normal exit cleanup. Never use `--force`, edit agent settings, enable disabled hooks or replace a custom or surviving package's registration.

Wait for asynchronous recovery and use `& $wta hooks status --json` to verify that each affected, previously enabled hook is installed and enabled and that its marketplace points to the official bundle or its managed cache. A valid path inside the still-present checkout is not success. If a registration still depends on the checkout or restoration cannot be verified, keep the checkout and report the blocker.

## Remove the worktree and local branch

From another checkout, ensure writers have stopped. Immediately before removal, recheck the path, branch, HEAD, tracked changes, untracked and ignored files, and submodule state against the preflight inventory. Stop on any new or unverified work.

Use `git worktree remove -- "<worktree-path>"` for a clean checkout. When local changes consist entirely of verified disposable artifacts, run `git worktree remove --force -- "<worktree-path>"`. Remove those artifacts with the checkout, without copying, archiving or backing them up. Confirm the folder and registration are gone before running `git branch -d -- "<branch>"` for its local branch.

Report what was removed and anything left behind. If Git refuses a step, report the blocker rather than escalating to a second force flag or deleting the folder by hand.
