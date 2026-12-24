# RTL Support — Design Notes

**Status:** Implemented.

This document explains the right-to-left (RTL) layout work that
accompanies the localization effort, so that future contributors can
see *why* the implementation is shaped the way it is. The code lives
in `src/cascadia/inc/RtlHelper.h` (C++ / TerminalPage) and `tools/wta/src/rtl.rs`
(Rust / `wta`); this note is the design background.

## Why this exists

The localization pass translated text for several right-to-left
scripts. Translated text is only half of RTL support — the *layout*
also needs to mirror (right-to-left flow, right-aligned columns,
primary buttons swap sides, etc.).

## RTL coverage

Every locale the OS classifies as right-to-left is supported — the
helpers delegate to the Windows locale database, so the set is the
OS's, not ours. For end-to-end validation we use the pseudo-mirrored
pseudo-locale `qps-plocm`, which Microsoft ships specifically so apps
can verify RTL / mirrored layouts without a real RTL build.

## Implementation overview

The product spans two stacks with very different layout primitives, so
each gets its own one-line wrapper around the OS locale database.

### Settings editor (C++ XAML)

`TerminalPage::_makeSettingsContent` applies the app's existing flow direction
to the settings page root. Navigation, search, setting cards, and Save / Discard
buttons inherit it through XAML. The direction follows the explicit language
setting or the first preferred resource language, even when some strings fall
back to English. Changing the language still requires relaunch; terminal pane
content remains left-to-right.

### `wta` TUI (Rust)

- The Rust TUI library has no native bidi engine; it draws monospaced
  cells left-to-right. The terminal emulator that hosts `wta` —
  Windows Terminal since 1.21 / preview — performs the actual character
  shaping. So the only useful `wta`-side action is right-aligning
  `Paragraph` widgets that render translated copy.
- `tools/wta/src/rtl.rs` exposes `is_rtl_locale(&str)` and
  `text_alignment()`. Classification delegates to the Win32
  reading-layout locale-info API via `windows-sys` (the
  `Win32_Globalization` feature) — the same OS classifier the C++ side
  uses, so both stacks agree by construction.
- Applied to the user-facing prose `Paragraph`s in `setup.rs`,
  `auth.rs`, `permission.rs` (both the full card and the compact
  fallback), `recommendations.rs` (nav hint), `chat.rs`, and the
  agents view loading / footer paragraphs in `agents_view.rs`.
- Status / token rows (input box, debug panel) are intentionally not
  flipped — those are visually anchored chrome where mirroring just
  confuses non-RTL readers of mixed-language UIs.

## Validation

Set `"language": "qps-plocm"` in `settings.json`:

- Agent pane: setup / auth / permission / recommendations / chat
  prose right-aligns.
- Settings editor: navigation moves to the right, setting cards mirror, and
  Save / Discard buttons move to the left. Relaunch with `en-US` to confirm
  the original left-to-right layout.


## What was intentionally skipped

The original investigation considered pulling a Unicode bidirectional
text crate for in-string reordering. We did not — Windows Terminal
performs the bidi shaping on rendered cells, and reordering cells in
`wta` would duplicate that work and risk disagreement with the host
terminal.

## File markers

This document lives at `doc/specs/rtl-investigation.md` as a design
record alongside the live code. See the linked code paths above for
the live behavior.
