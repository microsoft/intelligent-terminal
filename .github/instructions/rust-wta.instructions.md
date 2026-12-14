---
description: 'File-scoped conventions for the WTA Rust crate'
applyTo: 'tools/wta/**/*.rs'
---

# WTA Rust conventions

Apply alongside [Rust conventions](rust.instructions.md). Follow the
[WTA guide](../../tools/wta/AGENTS.md) for routing, toolchain compatibility
and required dependency notices.

## Runtime behavior

- Resolve state through `runtime_paths::intelligent_terminal_root()` and logs
  through `logging::log_dir()`. Never construct LocalAppData/package paths by
  hand.
- Use stable `tracing` targets and structured fields. Never log secrets,
  full provider configurations or session MCP bearer capabilities.
- Initialize logging once before substantive startup work and call
  `logging::shutdown_flush()` before every `std::process::exit`.
- Localize user-facing strings through `t!(...)`; follow
  `rust-localization.instructions.md` for locale-file changes.
- Preserve typed tab, window, helper and ACP session identities across awaits.

## Testing

- Cover reducers, routing, protocol translation and parsing with deterministic tests.
- Use mock ACP and render harnesses for protocol/UI behavior instead of timing
  sleeps or live services.
- Run the [explicit-target suite](../../AGENTS.md#wta) before committing
  or pushing behavior changes.
