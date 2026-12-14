---
description: 'Author focused, discoverable repository instructions without duplicating shared rules'
applyTo: '**/*.instructions.md'
---

# Authoring Copilot instructions

## Choose the narrowest useful scope

- Put shared repository rules in `AGENTS.md`, subtree invariants in the
  nearest `AGENTS.md` and Copilot task triggers in `.github/copilot-instructions.md`.
- For file-specific guidance, use `.github/instructions/<lowercase-name>.instructions.md`
  with YAML frontmatter. `applyTo` is required. Prefer a short, single-quoted
  `description` (1-500 characters). Separate multiple globs with commas.

```yaml
---
description: 'Preserve WTA runtime and testing conventions for Rust changes'
applyTo: 'tools/wta/**/*.rs'
---
```

- A task such as PR authoring has no reliable source-file glob. Link to its
  instructions from an explicit task trigger and scope `applyTo` to the
  instruction file itself for maintenance. See [PR authoring](pull-requests.instructions.md).
  Reserve `**` for rules needed on every task.

## Write and verify

- Use a descriptive heading and imperative rules. Name the expected outcome,
  the constraint and, where non-obvious, why it matters. Prefer one real
  example to generic advice or exhaustive procedures.
- Keep common build, test and validation commands directly usable in the
  shared guide. Include the working directory, prerequisites and non-obvious
  project preferences. Check examples against scripts when workflows change.
  Link to that guide instead of repeating commands in scoped rules.
- Point to code for changing defaults. Remove generic advice before removing
  repository-specific constraints or safety checks.
- Check links and examples against the checkout. Inspect discovery with
  `copilot instruction list --json` and check a matching and a nonmatching
  path. Discovery alone does not prove activation. For task triggers, check
  a representative prompt and an unrelated one in a fresh session.
