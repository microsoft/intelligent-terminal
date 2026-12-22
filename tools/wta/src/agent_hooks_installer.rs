// tools/wta/src/agent_hooks_installer.rs
//
// Auto-install / status / uninstall the wt-agent-hooks bridge for supported
// agent CLIs.
//
// Why this exists
// ===============
//
// The wta agent-pane registry transitions a session out of `IDLE` only when
// it receives `agent_event` broadcasts from the COM server. Those events
// originate from the native `wtcli agent-hook` bridge. If the user hasn't run
// a manual plugin-install step, the CLI never invokes the bridge, the registry
// stays empty, and the session management list looks frozen.
//
// Bundle = single source of truth (issue #20)
// -------------------------------------------
//
// The installable plugin contents live entirely under `tools/wta/wt-agent-hooks/`
// in the repo, in four CLI-specific subtrees:
//
//   tools/wta/wt-agent-hooks/
//     claude/                              <- passed to `claude plugin marketplace add`
//       .claude-plugin/marketplace.json
//       wt-agent-hooks/                    <- the plugin folder Claude copies
//         .claude-plugin/plugin.json
//         hooks/hooks.json
//     copilot/                             <- passed to `copilot plugin marketplace add`
//       .github/plugin/marketplace.json
//       wt-agent-hooks/
//         plugin.json                      <- Copilot-native root manifest
//         hooks/hooks.json
//     gemini-extension/                    <- passed to `gemini extensions install`
//       gemini-extension.json
//       hooks/hooks.json
//     codex/                               <- passed to `codex plugin marketplace add`
//       .agents/plugins/marketplace.json   <- Codex's mandatory sentinel location
//       wt-agent-hooks/                    <- the plugin folder Codex copies
//         .codex-plugin/plugin.json
//         hooks/hooks.json
//
// The MSIX package ships this directory next to `wta.exe` (see
// `CascadiaPackage.wapproj`'s `wt-agent-hooks` Content glob), so at runtime
// the installer just hands the per-CLI subdirectory to each CLI's marketplace
// command. No JSON is generated at runtime; no files are materialized into
// `%LOCALAPPDATA%\IntelligentTerminal\<cli>-plugin-src\`; no copies of any
// bundle file are embedded into `wta.exe` via `include_str!`. The bundle on
// disk is the **only** source of truth.
//
// Bundle resolution
// -----------------
//
// At startup, [`bundle::resolve_cli_dir`] walks a short candidate chain:
//
//   1. `WTA_HOOKS_BUNDLE_DIR` env var — explicit override (highest priority,
//      e.g. for distributors patching the bundle without rebuilding wta).
//   2. `<dir-of-current-exe>/wt-agent-hooks/` — where MSIX deposits the
//      bundle next to `wta.exe`.
//   3. Walk parents of `current_exe()` looking for `tools/wta/wt-agent-hooks/` —
//      dev-tree fallback for `cargo build` runs against a checked-out repo.
//
// If none resolve, the installer logs a warning and skips that CLI's install
// step. There is no embedded fallback: a missing bundle next to `wta.exe`
// in a packaged build is a build/deploy bug we want to surface loudly, not
// paper over with a stale baked-in copy.
//
// CLI registration
// ----------------
//
// Each CLI is registered via its own `marketplace add` / `extensions install`
// command — never by editing the CLI's settings/config files directly. Direct
// edits would have to re-serialize JSONC files and would silently strip
// header comments and any unknown user-managed fields.
//
// Per-CLI install flow:
//
//   * Claude:  `claude plugin marketplace add <bundle>/claude`
//              `claude plugin install wt-agent-hooks@wt-local`
//   * Copilot: `copilot plugin marketplace add <bundle>/copilot`
//              `copilot plugin install wt-agent-hooks@wt-local`
//   * Gemini:  `gemini extensions install <bundle>/gemini-extension`
//
// All spawns are best-effort: failures (e.g. `<cli>.exe` not on PATH, or
// "marketplace already added") are logged at warn/info and never crash
// startup.
//
// For Claude specifically: prior wta builds wrote a wta-tagged `hooks` block
// directly into `~/.claude/settings.json`. We strip that legacy block on
// every startup before invoking `claude plugin install` so duplicate hook
// entries don't fire.
//
// Public surface for `wta hooks <action>` (Track 2 / #18)
// -------------------------------------------------------
//
// In addition to the install entry point [`apply_install_plan`], this module
// exposes two read-only / best-effort APIs that diagnostics and
// `Verify-AgentHooks.ps1` consume:
//
//   * [`status`] — describe per-CLI install state without writing.
//   * [`uninstall`] — best-effort uninstall for one CLI or all.
//
// Both return JSON-serializable reports with a `schema_version` field so
// downstream consumers can refuse to parse incompatible shapes. See
// [`StatusReport`] / [`UninstallReport`] for the full schema.

use std::fs;
use std::path::{Path, PathBuf};

use serde::Serialize;
use serde_json::Value;

mod antigravity;
mod codex_restore;
mod gemini_restore;
mod opencode;
mod opencode_restore;
pub(crate) mod restore_process;

// ---------------------------------------------------------------------------
// Constants
// ---------------------------------------------------------------------------

/// String used to tag every hook entry we manage so we can re-detect them
/// across runs and avoid duplicating entries on each wta launch.
const WTA_TAG: &str = "wt-agent-hooks";

/// Plugin name used in the Claude/Copilot plugin manifest and the
/// `enabledPlugins` map key. Must match `plugin.json`'s `name` field.
const PLUGIN_NAME: &str = "wt-agent-hooks";

/// Marketplace identifier under which our plugin lives. Claude/Copilot CLI
/// require marketplace names to be kebab-case (letters, numbers, hyphens —
/// no underscores). Used as:
///   * Folder name under `installed-plugins/<marketplace>/`.
///   * Key in `extraKnownMarketplaces` in settings.json.
///   * Suffix on `enabledPlugins` map keys (`<plugin>@<marketplace>`).
///
/// Older wta builds used `_direct` here, which Copilot CLI silently rejected
/// as a marketplace name (failing the kebab-case validator), causing the
/// plugin to never load even when the folder existed on disk.
const MARKETPLACE_NAME: &str = "wt-local";

/// Folder name installed under `~/.gemini/extensions/` for Gemini CLI.
const GEMINI_EXTENSION_DIR_NAME: &str = "wt-agent-hooks";

const OPENCODE_PLUGIN_JS: &str = "wt-agent-hooks.js";
const OPENCODE_LEGACY_BRIDGE_PS1: &str = "send-event.ps1";
const OPENCODE_MANIFEST: &str = "plugin.json";
const OPENCODE_SUPPORT_DIR: &str = "wt-agent-hooks";
const OPENCODE_MANAGED_MARKER: &str = "Managed by Intelligent Terminal: wt-agent-hooks";
const OPENCODE_MANIFEST_MANAGED_BY: &str = "Intelligent Terminal: wt-agent-hooks";

/// Schema version of the JSON returned by [`status`]. Bumped when the shape
/// or the set of possible string-enum values changes.
///
/// v5: added Antigravity's native CLI plugin integration.
///
/// v4: added the per-CLI `installed_version` and
/// `bundle_version` fields. Every other field answers "is something
/// installed?"; neither answered "is it the build this wta ships?", which is
/// the question a half-finished upgrade or a marketplace pointed at a stale
/// worktree actually leaves open. Both are omitted when unknown.
///
/// v3: added `marketplace_path` and `marketplace_path_valid`
/// per-CLI fields (#25). `marketplace_registered: true` no longer implies the
/// registered `source.path` actually exists on disk; consumers should consult
/// `marketplace_path_valid` for that.
///
/// v2: `bundle_source.kind` no longer includes `"embedded"` (the embedded
/// `include_str!` fallback was removed in #20). Possible kinds are
/// `env` / `exe-sibling` / `dev-tree` / `none`.
const STATUS_SCHEMA_VERSION: u32 = 5;

/// Schema version of the JSON returned by [`uninstall`].
///
/// v2 (this version): `staging_dir_removed` now describes the sweep of
/// **legacy** staging directories (no longer maintained by current wta) —
/// `%LOCALAPPDATA%\IntelligentTerminal\<cli>-plugin-src\<marketplace>\`
/// from #17, and `%LOCALAPPDATA%\IntelligentTerminal\hook-bundle-fallback\`
/// from the short-lived embedded-fallback materialization in #20. New wta
/// installs never write to either path; uninstall sweeps them so users
/// upgrading from older wta builds don't end up with orphan files.
const UNINSTALL_SCHEMA_VERSION: u32 = 2;

/// Schema version of the JSON returned by `wta hooks install --json`.
///
/// v1: initial shape — `clis[]` of `{ name, outcome, reason? }` where
/// `outcome` is `installed` / `skipped` / `failed`. Exists so the Settings
/// UI can name the CLI that failed instead of showing a single generic
/// "installation failed" line whose only remedy is reading the trace log.
const INSTALL_SCHEMA_VERSION: u32 = 1;

// ---------------------------------------------------------------------------
// Public CLI enum (consumed by `wta hooks --cli=<name>`)
// ---------------------------------------------------------------------------

/// One of the supported agent CLIs. Used as both a routing key (which
/// per-CLI helper to invoke) and as the `name` field in the JSON output.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CliKind {
    Copilot,
    Claude,
    Gemini,
    Codex,
    OpenCode,
    Antigravity,
}

fn opencode_status(on_path: bool, bin_path: Option<String>, home: Option<&Path>) -> CliStatus {
    let mut out = CliStatus {
        name: CliKind::OpenCode.name(),
        binary_on_path: on_path,
        binary_path: bin_path,
        marketplace_registered: false,
        marketplace_path: None,
        marketplace_path_valid: false,
        plugin_installed: false,
        plugin_enabled: false,
        installed_version: None,
        bundle_version: None,
        detection_fallback: None,
    };
    let Some(home) = home else { return out };
    let dir = opencode_plugins_dir(home);
    let support_dir = opencode_support_dir(home);
    let js = dir.join(OPENCODE_PLUGIN_JS);
    let managed_js = fs::read_to_string(&js)
        .map(|text| text.contains(OPENCODE_MANAGED_MARKER))
        .unwrap_or(false)
        || opencode::managed_entry(home);
    let managed_support = opencode_manifest_is_managed(&support_dir.join(OPENCODE_MANIFEST));
    let managed = managed_js || managed_support;
    let complete = opencode::complete(home);
    out.marketplace_registered = managed;
    out.marketplace_path = managed.then(|| dir.to_string_lossy().into_owned());
    out.marketplace_path_valid = complete;
    out.plugin_installed = complete;
    out.plugin_enabled = complete;
    out
}

fn opencode_manifest_is_managed(path: &Path) -> bool {
    fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .is_some_and(|manifest| {
            manifest.get("name").and_then(Value::as_str) == Some(PLUGIN_NAME)
                && manifest.get("managed_by").and_then(Value::as_str)
                    == Some(OPENCODE_MANIFEST_MANAGED_BY)
        })
}

impl CliKind {
    /// Iteration order also dictates the order rows appear in
    /// `wta hooks status` output.
    pub const ALL: &'static [CliKind] = &[
        CliKind::Copilot,
        CliKind::Claude,
        CliKind::Gemini,
        CliKind::Codex,
        CliKind::OpenCode,
        CliKind::Antigravity,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::Copilot => "copilot",
            Self::Claude => "claude",
            Self::Gemini => "gemini",
            Self::Codex => "codex",
            Self::OpenCode => "opencode",
            Self::Antigravity => "antigravity",
        }
    }

    pub fn from_name(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "copilot" => Some(Self::Copilot),
            "claude" => Some(Self::Claude),
            "gemini" => Some(Self::Gemini),
            "codex" => Some(Self::Codex),
            "opencode" => Some(Self::OpenCode),
            "antigravity" => Some(Self::Antigravity),
            _ => None,
        }
    }

    /// Folder name under `tools/wta/wt-agent-hooks/` that holds this CLI's
    /// installable subtree.
    fn dir_name(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Copilot => "copilot",
            Self::Gemini => "gemini-extension",
            Self::Codex => "codex",
            Self::OpenCode => "opencode",
            Self::Antigravity => "antigravity",
        }
    }

    fn executable(self) -> &'static str {
        crate::agent_registry::lookup_profile_by_id(self.name()).cli_executable
    }
}

/// Filter for `wta hooks uninstall --cli=...`.
#[derive(Debug, Clone, Copy)]
pub enum CliScope {
    All,
    One(CliKind),
}

impl CliScope {
    fn includes(self, k: CliKind) -> bool {
        match self {
            Self::All => true,
            Self::One(x) => x == k,
        }
    }
}

// ---------------------------------------------------------------------------
// Public JSON-serializable types
// ---------------------------------------------------------------------------

/// Per-CLI install state surfaced by [`status`].
///
/// `binary_on_path`/`binary_path` say whether the CLI itself is
/// installed. The remaining flags describe whether *our* plugin is
/// registered with that CLI. `detection_fallback` is set to `Some("fs")`
/// when the CLI command failed to spawn or returned unparseable output
/// and we used filesystem heuristics instead.
///
/// `marketplace_registered` only attests that the CLI knows about the
/// `wt-local` marketplace by name; it says nothing about whether the
/// registered source path still exists on disk. `marketplace_path` and
/// `marketplace_path_valid` (added in schema v3 / #25) cover that:
///
///   * `marketplace_path` — the `source.path` recorded with the CLI for
///     `directory`-shaped sources. `None` when no entry was found, when the
///     source is `github`-shaped (no local path is meaningful), or when the
///     CLI's source-of-truth file couldn't be read.
///   * `marketplace_path_valid` — `true` when the marketplace entry exists
///     AND its registered location is usable: `directory` sources require
///     `path` to point at an existing directory; `github` sources are always
///     valid (validity isn't local-filesystem-shaped). `false` when no entry
///     was found or the directory has been pruned out from under us
///     (the #21 staleness symptom this field exists to catch).
///
/// `installed_version` / `bundle_version` (schema v4) are the two halves of
/// "is the CLI running the hooks this wta ships?". They are deliberately
/// separate from the boolean flags: a CLI can be fully, validly installed and
/// still be a release behind, which every other field reports as healthy.
/// Keep this shape provider-neutral; use shared flags and detection reasons
/// for provider-specific installation checks.
#[derive(Debug, Clone, Serialize)]
pub struct CliStatus {
    pub name: &'static str,
    pub binary_on_path: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub binary_path: Option<String>,
    pub marketplace_registered: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub marketplace_path: Option<String>,
    pub marketplace_path_valid: bool,
    pub plugin_installed: bool,
    pub plugin_enabled: bool,
    /// `MAJOR.MINOR.PATCH` of the hook plugin the CLI currently has
    /// installed. `None` when nothing is installed, or when the CLI and its
    /// on-disk records both decline to say — "unknown version" is a normal
    /// state here, never an error.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub installed_version: Option<String>,
    /// `MAJOR.MINOR.PATCH` this wta's own hook bundle would install for the
    /// CLI. `None` when the bundle is unresolvable (`bundle_source.kind ==
    /// "none"`) or its manifest carries no parseable version.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bundle_version: Option<String>,
    /// Open-ended diagnostic reason; adding a reason does not change the schema.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detection_fallback: Option<&'static str>,
}

impl CliStatus {
    /// Empty placeholder used by [`status_scoped`] for CLIs that fall
    /// outside the requested scope. `binary_on_path = false` matches what
    /// "the CLI isn't on this machine" would report, so callers that
    /// filter on it (e.g. `run_hooks_install`'s `c.binary_on_path &&
    /// !c.plugin_installed` failure check) naturally skip these rows.
    fn stub_skipped(kind: CliKind) -> Self {
        Self {
            name: kind.name(),
            binary_on_path: false,
            binary_path: None,
            marketplace_registered: false,
            marketplace_path: None,
            marketplace_path_valid: false,
            plugin_installed: false,
            plugin_enabled: false,
            installed_version: None,
            bundle_version: None,
            detection_fallback: None,
        }
    }

    /// Apply a parsed `plugin list` result to the row.
    ///
    /// The listing answers four fields at once, `installed_version` among
    /// them. Applying them through one helper is what keeps a CLI from
    /// silently dropping the version the CLI just reported and falling back
    /// to the on-disk readers — which report what was *recorded*, not what is
    /// loaded, and can disagree.
    fn apply_presence(&mut self, presence: PluginPresence, marketplace_registered: bool) {
        self.plugin_installed = presence.installed;
        self.plugin_enabled = presence.enabled;
        self.installed_version = presence.version.map(|v| v.to_string());
        self.marketplace_registered = marketplace_registered;
    }
}

/// Top-level shape of `wta hooks status --json`. `bundle_source`
/// reports which entry in the bundle lookup chain supplied the hook
/// files for the running `wta` process — useful when debugging stale
/// installed hook commands.
#[derive(Debug, Clone, Serialize)]
pub struct StatusReport {
    pub schema_version: u32,
    pub clis: Vec<CliStatus>,
    pub bundle_source: BundleSourceInfo,
}

/// Resolved location of the `wt-agent-hooks/` bundle the running `wta`
/// is using. `kind` is one of `"env" | "exe-sibling" | "dev-tree" | "none"`.
/// `"none"` means no on-disk bundle was resolvable through any of the
/// candidate roots — the installer logs a warning and skips registration
/// in that state.
#[derive(Debug, Clone, Serialize)]
pub struct BundleSourceInfo {
    pub kind: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
}

/// Per-CLI outcome of [`uninstall`]. Each of the optional booleans is
/// `Some(true)` when the matching CLI command succeeded, `Some(false)`
/// when it ran but failed, and `None` when we skipped it (e.g. CLI not
/// on PATH so we can't invoke `<cli> plugin uninstall`).
#[derive(Debug, Clone, Serialize)]
pub struct CliUninstallResult {
    pub name: &'static str,
    pub attempted: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plugin_uninstalled: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub marketplace_removed: Option<bool>,
    /// True when every legacy staging directory (#17 LOCALAPPDATA staging
    /// and #20 hook-bundle-fallback materialization) is either absent or
    /// removed successfully. New wta installs don't write to either
    /// location, so this is `true` on a clean machine.
    pub staging_dir_removed: bool,
    pub messages: Vec<String>,
}

impl CliUninstallResult {
    fn succeeded(&self) -> bool {
        self.plugin_uninstalled != Some(false)
            && self.marketplace_removed != Some(false)
            && self.staging_dir_removed
    }
}

/// Top-level shape of `wta hooks uninstall --json`.
#[derive(Debug, Clone, Serialize)]
pub struct UninstallReport {
    pub schema_version: u32,
    pub clis: Vec<CliUninstallResult>,
}

impl UninstallReport {
    pub fn succeeded(&self) -> bool {
        self.clis.iter().all(CliUninstallResult::succeeded)
    }
}

/// Per-CLI outcome of an install run, as reported by
/// `wta hooks install --json`.
///
/// `outcome` uses stable strings for scripts consuming the public CLI report.
#[derive(Debug, Clone, Serialize)]
pub struct CliInstallResult {
    pub name: &'static str,
    /// `"installed"` | `"skipped"` | `"failed"`.
    pub outcome: &'static str,
    /// Present when a failure or skip has a specific explanation.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

pub const INSTALL_OUTCOME_INSTALLED: &str = "installed";
pub const INSTALL_OUTCOME_SKIPPED: &str = "skipped";
pub const INSTALL_OUTCOME_FAILED: &str = "failed";

/// Top-level shape of `wta hooks install --json`.
#[derive(Debug, Clone, Serialize)]
pub struct InstallReport {
    pub schema_version: u32,
    pub clis: Vec<CliInstallResult>,
}

impl InstallReport {
    pub fn new(clis: Vec<CliInstallResult>) -> Self {
        Self {
            schema_version: INSTALL_SCHEMA_VERSION,
            clis,
        }
    }
}

// ---------------------------------------------------------------------------
// Bundle resolver
// ---------------------------------------------------------------------------

mod bundle {
    //! Resolution of the per-CLI bundle directory for hand-off to
    //! `<cli> plugin marketplace add` / `gemini extensions install`.
    //!
    //! Lookup chain (first hit wins):
    //!
    //!   1. `WTA_HOOKS_BUNDLE_DIR` env var — absolute path to a
    //!      `wt-agent-hooks/`-shaped directory (highest priority).
    //!   2. `<dir-of-current-exe>/wt-agent-hooks/` — where the MSIX
    //!      package deposits the loose bundle next to `wta.exe`.
    //!   3. Walk parents of `current_exe()` looking for
    //!      `tools/wta/wt-agent-hooks/` — dev-tree fallback that mirrors
    //!      the walk in `_ResolveWtaExePath` (TerminalSettingsEditor).
    //!
    //! Returns `None` if no on-disk copy is resolvable. The caller is
    //! expected to log a warning and skip that CLI's install step. There
    //! is deliberately no embedded fallback — see the module-level
    //! comment in `agent_hooks_installer.rs` for rationale.

    use super::{BundleSourceInfo, CliKind};
    use std::path::PathBuf;

    /// Resolve the on-disk per-CLI bundle directory. Returns `None` when
    /// no loose copy is found anywhere in the candidate chain; callers
    /// should log + skip in that case.
    pub(super) fn resolve_cli_dir(cli: CliKind) -> Option<PathBuf> {
        let resolved = find_loose_dir(cli, &candidate_roots());
        if let Some(ref path) = resolved {
            tracing::debug!(
                target: "agent_hooks",
                cli = ?cli,
                path = %path.display(),
                "resolved bundle from loose copy",
            );
        }
        resolved
    }

    /// Identify which root in the lookup chain supplied the bundle. Used
    /// by `wta hooks status` to surface the resolved source for support
    /// diagnosis. `kind` is one of `"env" | "exe-sibling" | "dev-tree" |
    /// "none"`.
    pub(super) fn resolve_source() -> BundleSourceInfo {
        // Each candidate is "real" if at least one CLI subtree exists
        // under it — guards against an empty `WTA_HOOKS_BUNDLE_DIR` or a
        // half-populated layout.
        let any_subtree = |root: &std::path::Path| -> bool {
            CliKind::ALL
                .iter()
                .any(|c| root.join(c.dir_name()).is_dir())
        };

        let env = std::env::var_os("WTA_HOOKS_BUNDLE_DIR")
            .map(PathBuf::from)
            .filter(|p| !p.as_os_str().is_empty());
        if let Some(p) = &env {
            if any_subtree(p) {
                return BundleSourceInfo {
                    kind: "env",
                    path: Some(p.display().to_string()),
                };
            }
        }

        let exe = std::env::current_exe().ok();
        if let Some(exe_dir) = exe.as_ref().and_then(|p| p.parent()) {
            let sib = exe_dir.join("wt-agent-hooks");
            if any_subtree(&sib) {
                return BundleSourceInfo {
                    kind: "exe-sibling",
                    path: Some(sib.display().to_string()),
                };
            }
        }

        if let Some(exe) = exe.as_ref() {
            let mut cursor = exe.parent().map(|p| p.to_path_buf());
            while let Some(dir) = cursor {
                let candidate = dir.join("tools").join("wta").join("wt-agent-hooks");
                if any_subtree(&candidate) {
                    return BundleSourceInfo {
                        kind: "dev-tree",
                        path: Some(candidate.display().to_string()),
                    };
                }
                let parent = dir.parent().map(|p| p.to_path_buf());
                if parent.as_ref().map(|p| p == &dir).unwrap_or(true) {
                    break;
                }
                cursor = parent;
            }
        }

        BundleSourceInfo {
            kind: "none",
            path: None,
        }
    }

    /// Test seam: separate loose-copy lookup from candidate-root computation
    /// so unit tests can inject a deterministic chain without mutating
    /// process-wide env state.
    pub(super) fn find_loose_dir(cli: CliKind, roots: &[PathBuf]) -> Option<PathBuf> {
        for root in roots {
            let candidate = root.join(cli.dir_name());
            if candidate.is_dir() {
                return Some(candidate);
            }
        }
        None
    }

    /// Resolve candidate roots fresh on every call. The installer only
    /// resolves ~3 directories per run, so the cost (a few `parent()`
    /// hops + `is_dir` stat) is negligible. Computing per-call also keeps
    /// tests honest: a `OnceLock` cache caused races where one test
    /// populated the chain before another test could set
    /// `WTA_HOOKS_BUNDLE_DIR`.
    pub(super) fn candidate_roots() -> Vec<PathBuf> {
        let mut out = Vec::with_capacity(3);

        if let Some(env) = std::env::var_os("WTA_HOOKS_BUNDLE_DIR") {
            let p = PathBuf::from(env);
            if !p.as_os_str().is_empty() {
                out.push(p);
            }
        }

        let exe = std::env::current_exe().ok();
        if let Some(exe_dir) = exe.as_ref().and_then(|p| p.parent()) {
            out.push(exe_dir.join("wt-agent-hooks"));
        }

        if let Some(exe) = exe.as_ref() {
            let mut cursor = exe.parent().map(|p| p.to_path_buf());
            while let Some(dir) = cursor {
                let candidate = dir.join("tools").join("wta").join("wt-agent-hooks");
                if candidate.is_dir() {
                    out.push(candidate);
                    break;
                }
                let parent = dir.parent().map(|p| p.to_path_buf());
                if parent.as_ref().map(|p| p == &dir).unwrap_or(true) {
                    break;
                }
                cursor = parent;
            }
        }

        out
    }
}

// ---------------------------------------------------------------------------
// Public install entry points
// ---------------------------------------------------------------------------

/// What one CLI's install attempt actually did.
///
/// The three states matter because "nothing happened" and "something went
/// wrong" are not the same answer, and the previous `bool` return conflated
/// them: a CLI that simply isn't on the machine reported `false`, exactly like
/// a plugin install that failed. Callers that surface failures to the user need
/// to tell those apart, or every machine without Gemini installed would report
/// a Gemini install error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstallOutcome {
    /// The install commands ran and reported success.
    Installed,
    /// Nothing was attempted — the CLI isn't present, or no bundle resolved.
    Skipped,
    /// An install command ran and failed. Carries a user-facing reason.
    Failed(String),
}

impl InstallOutcome {
    /// True only when the install actually landed. Preserves the meaning the
    /// old `bool` return carried at its call sites.
    fn installed(&self) -> bool {
        matches!(self, InstallOutcome::Installed)
    }
}

/// A per-CLI install failure, ready to show the user.
#[derive(Debug, Clone)]
pub struct InstallFailure {
    pub cli: &'static str,
    pub reason: String,
}

/// Result of reconciling the installed agent CLIs with the bundled hooks.
///
/// The CLI install path uses the detailed fields for its structured result,
/// while master startup only needs [`Self::succeeded`] and the logged
/// per-CLI failures.
pub struct ReconciliationResult {
    pub plan: Vec<(CliKind, InstallAction)>,
    pub spawn_failures: Vec<InstallFailure>,
    pub status: StatusReport,
    pub missing: Vec<&'static str>,
}

impl ReconciliationResult {
    pub fn succeeded(&self) -> bool {
        self.spawn_failures.is_empty() && self.missing.is_empty()
    }
}

/// What an install pass should do for one CLI.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstallAction {
    /// The bridge is complete and not known to be behind the bundle. Nothing
    /// to do.
    Skip,
    /// Nothing usable is registered — or what is registered is partial,
    /// disabled, or points at a path that no longer exists. Run the first-run
    /// install flow.
    Install,
    /// The bridge is complete but older than the bundle. Run the per-CLI
    /// upgrade flow, **not** the install flow: every supported CLI answers a
    /// second `plugin install` with "already installed" and changes nothing,
    /// so installing here would report a success that never happened.
    Upgrade,
}

/// Decide what an install pass should do for one CLI, from its status row.
///
/// Pure — no IO, no spawns. Splits the cases automatic reconciliation and
/// the default `wta hooks install` flow have to tell apart:
///
///   * incomplete in any way (not on PATH, marketplace missing or pointing at
///     a pruned path, plugin missing or disabled, or a verdict that came from
///     filesystem heuristics rather than the CLI itself) → [`InstallAction::Install`];
///   * complete but registered against a directory other than the bundle this
///     wta ships, or a release behind it → [`InstallAction::Upgrade`], because
///     `install` cannot do either: a second `plugin install` reports "already
///     installed" and `marketplace add` no-ops on an already-registered name,
///     so neither the version nor the path would move;
///   * complete, current, and correctly registered → [`InstallAction::Skip`].
///
/// An unreadable version on either side lands in `Skip`: we can't prove the
/// bridge is stale, and running `install` against a complete bridge would
/// no-op anyway.
///
/// `expected_dir` is the directory `cli`'s registration should name — see
/// [`expected_registration_dir_for`]. `None` disables the path check, which is
/// the right default when no bundle is resolvable: there is nothing to point a
/// registration at.
pub fn decide_install_action(
    cli: CliKind,
    status: &CliStatus,
    expected_dir: Option<&Path>,
) -> InstallAction {
    let complete = status.binary_on_path
        && status.marketplace_registered
        && status.marketplace_path_valid
        && status.plugin_installed
        && status.plugin_enabled
        && status.detection_fallback.is_none();
    if !complete {
        return InstallAction::Install;
    }
    // A complete, current install can still be registered against the bundle
    // a previous Intelligent Terminal build shipped. `marketplace_path_valid`
    // above misses it whenever that directory still exists — another worktree,
    // a package version not yet cleaned up — and the version comparison below
    // misses it always, because both trees carry the same hook version. Route
    // it to the upgrade flow, whose per-CLI probe picks the right repair.
    if registration_moved(cli, status, expected_dir) {
        return InstallAction::Upgrade;
    }
    let parse = |v: &Option<String>| v.as_deref().and_then(|s| s.parse::<Version>().ok());
    match (
        parse(&status.installed_version),
        parse(&status.bundle_version),
    ) {
        (Some(installed), Some(bundled)) if installed < bundled => InstallAction::Upgrade,
        _ => InstallAction::Skip,
    }
}

/// True when the CLI's recorded `wt-local` registration names a directory
/// outside the one this wta expects.
///
/// Only Copilot, Claude and Codex record a marketplace source in
/// `marketplace_path`. Gemini and OpenCode reuse the field for the directory
/// they install *into*, which is never the bundle, so comparing it would
/// report them as moved on every pass.
fn registration_moved(cli: CliKind, status: &CliStatus, expected_dir: Option<&Path>) -> bool {
    if !matches!(cli, CliKind::Copilot | CliKind::Claude | CliKind::Codex) {
        return false;
    }
    let (Some(recorded), Some(expected)) = (status.marketplace_path.as_deref(), expected_dir)
    else {
        return false;
    };
    !path_under_dir(Path::new(recorded), expected)
}

/// The directory `cli`'s `wt-local` registration is expected to name, or
/// `None` when no bundle is resolvable.
///
/// Shared by the install planner and per-CLI upgrade flow so both judge a
/// registration against the same directory.
pub fn expected_registration_dir_for(cli: CliKind) -> Option<PathBuf> {
    bundle::resolve_cli_dir(cli).map(|dir| expected_registration_dir(cli, &dir))
}

/// Build the install/upgrade plan used by every automatic hook trigger.
///
/// Complete current bridges are omitted. Missing, partial, disabled, or
/// fallback-detected bridges are installed; complete stale bridges are
/// upgraded through the CLI-specific repair path.
pub fn build_reconciliation_plan(
    scope: CliScope,
    status: &StatusReport,
) -> Vec<(CliKind, InstallAction)> {
    build_reconciliation_plan_for_home(scope, status, home_dir().as_deref())
}

fn build_reconciliation_plan_for_home(
    scope: CliScope,
    status: &StatusReport,
    home: Option<&Path>,
) -> Vec<(CliKind, InstallAction)> {
    CliKind::ALL
        .iter()
        .copied()
        .filter(|kind| scope.includes(*kind))
        .filter_map(|kind| {
            let entry = status.clis.iter().find(|entry| entry.name == kind.name())?;
            if !entry.binary_on_path || home.is_some_and(|home| preserve_hook_config(kind, home)) {
                return None;
            }
            let expected_dir = expected_registration_dir_for(kind);
            let action = decide_install_action(kind, entry, expected_dir.as_deref());
            tracing::info!(
                target: "agent_hooks",
                cli = kind.name(),
                action = ?action,
                "hook reconciliation plan",
            );
            match action {
                InstallAction::Skip => None,
                other => Some((kind, other)),
            }
        })
        .collect()
}

fn preserve_hook_config(cli: CliKind, home: &Path) -> bool {
    let plugin_id = format!("{PLUGIN_NAME}@{MARKETPLACE_NAME}");
    let disabled_in_settings = |config: &Value| {
        config
            .get("enabledPlugins")
            .and_then(|plugins| plugins.get(&plugin_id))
            .is_some_and(|enabled| enabled.as_bool() != Some(true))
    };
    match cli {
        CliKind::Claude => {
            let default = home.join(".claude");
            let configured = std::env::var_os("CLAUDE_CONFIG_DIR")
                .filter(|path| !path.is_empty())
                .map(PathBuf::from);
            protect_hook_setting(&default.join("settings.json"), disabled_in_settings)
                || configured
                    .filter(|root| *root != default)
                    .is_some_and(|root| {
                        protect_hook_setting(&root.join("settings.json"), disabled_in_settings)
                    })
        }
        CliKind::Copilot => {
            let disabled_in_config = |config: &Value| {
                config
                    .get("installedPlugins")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter(|plugin| {
                        plugin.get("name").and_then(Value::as_str) == Some(PLUGIN_NAME)
                            && plugin.get("marketplace").and_then(Value::as_str)
                                == Some(MARKETPLACE_NAME)
                    })
                    .filter_map(|plugin| plugin.get("enabled"))
                    .any(|enabled| enabled.as_bool() != Some(true))
            };
            let disabled_at = |root: &Path| {
                let mut enabled_marketplace = None;
                protect_hook_setting(&root.join("settings.json"), |settings| {
                    if settings
                        .get("enabledPlugins")
                        .and_then(|plugins| plugins.get(&plugin_id))
                        .and_then(Value::as_bool)
                        == Some(true)
                    {
                        enabled_marketplace = Some(copilot_marketplace_from_settings(settings));
                    }
                    disabled_in_settings(settings)
                }) || protect_hook_setting(&root.join("config.json"), |config| {
                    disabled_in_config(config)
                        && enabled_marketplace
                            .and_then(copilot_live_registration)
                            .is_none()
                })
            };
            let default = home.join(".copilot");
            disabled_at(&default)
                || std::env::var_os("COPILOT_HOME")
                    .filter(|path| !path.is_empty())
                    .map(PathBuf::from)
                    .filter(|root| *root != default)
                    .is_some_and(|root| disabled_at(&root))
        }
        CliKind::Antigravity => {
            let path = home.join(".gemini").join("config").join("config.json");
            protect_hook_setting(&path, |config| {
                config
                    .get("plugins")
                    .and_then(|plugins| plugins.get(PLUGIN_NAME))
                    .and_then(|plugin| plugin.get("enabled"))
                    .is_some_and(|enabled| enabled.as_bool() != Some(true))
            })
        }
        CliKind::Gemini => {
            let configured = gemini_restore::config_home(home);
            gemini_restore::protects(home)
                || (configured != home && gemini_restore::protects(&configured))
        }
        CliKind::Codex => {
            let default = home.join(".codex").join("config.toml");
            let configured = codex_restore::config_path(home);
            let protects =
                |path| !matches!(codex_restore::user_enabled(path), Ok(None | Some(true)));
            protects(&default) || (configured != default && protects(&configured))
        }
        CliKind::OpenCode => opencode_restore::protects(home),
    }
}

fn protect_hook_setting(path: &Path, is_disabled: impl FnOnce(&Value) -> bool) -> bool {
    match read_hook_config(path) {
        Ok(Some(config)) => is_disabled(&config),
        Ok(None) => false,
        Err(()) => {
            tracing::warn!(target: "agent_hooks", "skipping repair: cannot read hook enablement configuration");
            true
        }
    }
}

fn read_hook_config(path: &Path) -> Result<Option<Value>, ()> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(()),
    };
    let config: Value = serde_json::from_str(&strip_jsonc_line_comments(&text)).map_err(|_| ())?;
    if !config.is_object() {
        return Err(());
    }
    Ok(Some(config))
}

pub(crate) fn protected_hook_configs(scope: CliScope) -> Vec<&'static str> {
    let Some(home) = home_dir() else {
        return Vec::new();
    };
    CliKind::ALL
        .iter()
        .copied()
        .filter(|kind| scope.includes(*kind) && preserve_hook_config(*kind, &home))
        .map(CliKind::name)
        .collect()
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum HookRestoreOutcome {
    Unchanged,
    ReEnabled,
    Blocked,
    Failed,
    Unverified,
}

fn restore_claude_user_hook(
    config_dir: &Path,
    run: impl FnMut(&[&str]) -> Option<String>,
) -> HookRestoreOutcome {
    let plugin_id = format!("{PLUGIN_NAME}@{MARKETPLACE_NAME}");
    let user_install_enabled = |stdout: &str| {
        let rows: Vec<Value> = serde_json::from_str(stdout).map_err(|_| ())?;
        let mut user_rows = rows.iter().filter(|row| {
            row.get("id").and_then(Value::as_str) == Some(plugin_id.as_str())
                && row.get("scope").and_then(Value::as_str) == Some("user")
        });
        let enabled = user_rows
            .next()
            .map(|row| row.get("enabled").and_then(Value::as_bool).ok_or(()))
            .transpose()?;
        if user_rows.next().is_some() {
            return Err(());
        }
        Ok(enabled)
    };
    restore_user_hook(
        config_dir,
        &plugin_id,
        &["plugin", "enable", &plugin_id, "--scope", "user"],
        user_install_enabled,
        run,
    )
}

fn restore_copilot_user_hook(
    config_dir: &Path,
    mut run: impl FnMut(&[&str]) -> Option<String>,
) -> HookRestoreOutcome {
    let plugin_id = format!("{PLUGIN_NAME}@{MARKETPLACE_NAME}");
    let copied_disabled = read_hook_config(&config_dir.join("config.json"))
        .ok()
        .flatten()
        .is_some_and(|config| {
            config
                .get("installedPlugins")
                .and_then(Value::as_array)
                .is_some_and(|entries| {
                    entries.iter().any(|entry| {
                        entry.get("name").and_then(Value::as_str) == Some(PLUGIN_NAME)
                            && entry.get("marketplace").and_then(Value::as_str)
                                == Some(MARKETPLACE_NAME)
                            && entry.get("enabled").and_then(Value::as_bool) == Some(false)
                    })
                })
        });
    let user_install_enabled = |stdout: &str| {
        let rows: Vec<Value> = serde_json::from_str(stdout).map_err(|_| ())?;
        let mut matches = rows.iter().filter(|row| {
            row.get("name").and_then(Value::as_str) == Some(PLUGIN_NAME)
                && row.get("marketplace").and_then(Value::as_str) == Some(MARKETPLACE_NAME)
        });
        let row = matches.next();
        if matches.next().is_some() {
            return Err(());
        }
        // Only the live marketplace install is paired with the user settings switch.
        row.filter(|row| row.get("source").and_then(Value::as_str) == Some("live"))
            .map(|row| row.get("enabled").and_then(Value::as_bool).ok_or(()))
            .transpose()
    };
    let outcome = restore_user_hook(
        config_dir,
        &plugin_id,
        &["plugin", "enable", &plugin_id],
        user_install_enabled,
        &mut run,
    );
    if outcome == HookRestoreOutcome::Unchanged && copied_disabled {
        let live_enabled = read_hook_config(&config_dir.join("settings.json"))
            .ok()
            .flatten()
            .is_some_and(|settings| {
                settings
                    .get("enabledPlugins")
                    .and_then(|enabled| enabled.get(&plugin_id))
                    .and_then(Value::as_bool)
                    == Some(true)
            });
        if !live_enabled
            || !run(&["plugin", "list", "--json"])
                .is_some_and(|output| user_install_enabled(&output) == Ok(Some(true)))
        {
            return HookRestoreOutcome::Blocked;
        }
    }
    outcome
}

fn restore_user_hook(
    config_dir: &Path,
    plugin_id: &str,
    enable_args: &[&str],
    user_install_enabled: impl Fn(&str) -> Result<Option<bool>, ()>,
    mut run: impl FnMut(&[&str]) -> Option<String>,
) -> HookRestoreOutcome {
    use HookRestoreOutcome::*;

    let settings = config_dir.join("settings.json");
    let setting = || {
        read_hook_config(&settings)?
            .as_ref()
            .and_then(|config| config.get("enabledPlugins"))
            .and_then(|plugins| plugins.get(plugin_id))
            .map(|enabled| enabled.as_bool().ok_or(()))
            .transpose()
    };
    let list_args = ["plugin", "list", "--json"];

    match setting() {
        Ok(Some(false)) => {}
        Ok(_) => return Unchanged,
        Err(()) => return Unverified,
    }
    let Some(listing) = run(&list_args) else {
        return Unverified;
    };
    match user_install_enabled(&listing) {
        Ok(Some(false)) => {}
        Ok(_) => return Blocked,
        Err(()) => return Unverified,
    }
    // The configuration may have changed while the provider was listing plugins.
    match setting() {
        Ok(Some(false)) => {}
        Ok(_) => return Unchanged,
        Err(()) => return Unverified,
    }
    if run(enable_args).is_none() {
        return Failed;
    }
    let now_enabled = run(&list_args).and_then(|after| user_install_enabled(&after).ok().flatten());
    if now_enabled == Some(true) && setting() == Ok(Some(true)) {
        ReEnabled
    } else {
        Unverified
    }
}

pub(crate) fn restore_session_hooks(
    allow_claude: bool,
    allow_copilot: bool,
    allow_antigravity: bool,
    allow_gemini: bool,
    allow_codex: bool,
    allow_opencode: bool,
    settings: &Path,
    active: impl Fn() -> bool,
) -> Vec<(&'static str, HookRestoreOutcome)> {
    use HookRestoreOutcome::*;

    use std::{
        cell::Cell,
        time::{Duration, Instant},
    };
    let deadline = Instant::now() + Duration::from_secs(100);
    let invalidated = Cell::new(false);
    let active = || {
        if !active() || !restore_process::sessions_enabled(settings) {
            invalidated.set(true);
        }
        !invalidated.get() && Instant::now() < deadline
    };
    if !active() {
        return Vec::new();
    }
    let Some(home) = home_dir() else {
        return [
            (CliKind::Claude, allow_claude),
            (CliKind::Copilot, allow_copilot),
            (CliKind::Antigravity, allow_antigravity),
            (CliKind::Gemini, allow_gemini),
            (CliKind::Codex, allow_codex),
            (CliKind::OpenCode, allow_opencode),
        ]
        .into_iter()
        .filter_map(|(kind, allowed)| allowed.then_some((kind.name(), Unverified)))
        .collect();
    };
    let guard = wait_for_hook_mutex(HOOK_MUTATION_MUTEX, Duration::from_secs(6), &active);
    CliKind::ALL
        .iter()
        .copied()
        .take_while(|_| active())
        .filter(|kind| preserve_hook_config(*kind, &home))
        .filter(|kind| cli_binary_on_path(*kind))
        .map(|kind| {
            let provider = restore_process::Provider {
                kind,
                settings,
                requested: &active,
                deadline: deadline.min(
                    Instant::now()
                        + Duration::from_secs(if kind == CliKind::Gemini { 32 } else { 18 }),
                ),
            };
            let run = |args: &[&str]| provider.run(args, &[], None).map(|result| result.stdout);
            let outcome = match kind {
                CliKind::Claude if allow_claude && guard.is_ok() => {
                    let config_dir = std::env::var_os("CLAUDE_CONFIG_DIR")
                        .filter(|path| !path.is_empty())
                        .map_or_else(|| home.join(".claude"), PathBuf::from);
                    restore_claude_user_hook(&config_dir, run)
                }
                CliKind::Copilot if allow_copilot && guard.is_ok() => {
                    let config_dir = std::env::var_os("COPILOT_HOME")
                        .filter(|path| !path.is_empty())
                        .map_or_else(|| home.join(".copilot"), PathBuf::from);
                    restore_copilot_user_hook(&config_dir, run)
                }
                CliKind::Antigravity if allow_antigravity && guard.is_ok() => {
                    antigravity::restore(&home, &provider)
                }
                CliKind::Gemini if allow_gemini && guard.is_ok() => {
                    gemini_restore::restore(&gemini_restore::config_home(&home), &provider)
                }
                CliKind::Codex if allow_codex && guard.is_ok() => {
                    codex_restore::restore(&codex_restore::config_path(&home), &provider)
                }
                CliKind::Claude if allow_claude => Unverified,
                CliKind::Copilot if allow_copilot => Unverified,
                CliKind::Antigravity if allow_antigravity => Unverified,
                CliKind::Gemini if allow_gemini => Unverified,
                CliKind::Codex if allow_codex => Unverified,
                _ => Blocked,
            };
            (kind.name(), outcome)
        })
        .collect()
}

/// Execute a per-CLI plan of [`InstallAction`]s.
///
/// Per-CLI failures are recorded and the loop continues — one CLI's broken
/// install must not hide the others. `Skip` entries are accepted and ignored
/// so callers may pass a full plan or a pre-filtered one.
pub fn apply_install_plan(plan: &[(CliKind, InstallAction)]) -> Vec<InstallFailure> {
    if plan
        .iter()
        .all(|(_, action)| matches!(action, InstallAction::Skip))
    {
        return Vec::new();
    }

    let _mutation_guard = match acquire_hook_mutation_mutex() {
        Ok(guard) => guard,
        Err(reason) => {
            return plan
                .iter()
                .filter(|(_, action)| !matches!(action, InstallAction::Skip))
                .map(|(cli, _)| InstallFailure {
                    cli: cli.name(),
                    reason: reason.clone(),
                })
                .collect();
        }
    };

    let Some(home) = home_dir() else {
        tracing::debug!(target: "agent_hooks", "no HOME/USERPROFILE; skipping");
        return Vec::new();
    };
    apply_install_plan_locked(plan, &home)
}

fn apply_install_plan_locked(
    plan: &[(CliKind, InstallAction)],
    home: &Path,
) -> Vec<InstallFailure> {
    apply_install_plan_locked_with(plan, home, |cli, action| match action {
        InstallAction::Skip => None,
        InstallAction::Install => match install_one(cli, home) {
            InstallOutcome::Failed(reason) => Some(reason),
            InstallOutcome::Installed | InstallOutcome::Skipped => None,
        },
        InstallAction::Upgrade => upgrade_one_cli(cli, home, read_bundled_version(cli)).err(),
    })
}

fn apply_install_plan_locked_with(
    plan: &[(CliKind, InstallAction)],
    home: &Path,
    mut apply: impl FnMut(CliKind, InstallAction) -> Option<String>,
) -> Vec<InstallFailure> {
    let mut failures = Vec::new();
    for (cli, action) in plan.iter().copied() {
        if matches!(action, InstallAction::Skip) || preserve_hook_config(cli, home) {
            continue;
        }
        if let Some(reason) = apply(cli, action) {
            failures.push(InstallFailure {
                cli: cli.name(),
                reason,
            });
        }
    }
    failures
}

struct HookMutationMutex(windows_sys::Win32::Foundation::HANDLE);

impl Drop for HookMutationMutex {
    fn drop(&mut self) {
        unsafe {
            windows_sys::Win32::System::Threading::ReleaseMutex(self.0);
            windows_sys::Win32::Foundation::CloseHandle(self.0);
        }
    }
}

const HOOK_MUTATION_MUTEX: &str = "Local\\Microsoft.WindowsTerminal.Wta.HookMutation";

fn acquire_hook_mutation_mutex() -> Result<HookMutationMutex, String> {
    wait_for_hook_mutex(
        HOOK_MUTATION_MUTEX,
        std::time::Duration::from_secs(60),
        &|| true,
    )
}

fn wait_for_hook_mutex(
    name: &str,
    timeout: std::time::Duration,
    active: &impl Fn() -> bool,
) -> Result<HookMutationMutex, String> {
    use windows_sys::Win32::Foundation::{WAIT_ABANDONED, WAIT_OBJECT_0};
    use windows_sys::Win32::System::Threading::{CreateMutexW, WaitForSingleObject};

    let name: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
    let handle = unsafe { CreateMutexW(std::ptr::null(), 0, name.as_ptr()) };
    if handle.is_null() {
        return Err("failed to create the agent hook mutation lock".to_string());
    }

    let deadline = std::time::Instant::now() + timeout;
    while active() && std::time::Instant::now() < deadline {
        let wait = unsafe { WaitForSingleObject(handle, 25) };
        if wait == WAIT_OBJECT_0 || wait == WAIT_ABANDONED {
            return Ok(HookMutationMutex(handle));
        }
        if wait != windows_sys::Win32::Foundation::WAIT_TIMEOUT {
            break;
        }
    }
    unsafe { windows_sys::Win32::Foundation::CloseHandle(handle) };
    Err("could not acquire the agent hook update lock".to_string())
}

/// Ensure every installed CLI in `scope` has a complete, current hook bridge.
///
/// This is the single automatic reconciliation path used by master startup and
/// by the default `wta hooks install`, which Terminal invokes after session
/// management is enabled or the selected built-in agent changes.
pub fn reconcile_agent_hooks(scope: CliScope) -> ReconciliationResult {
    let _mutation_guard = match acquire_hook_mutation_mutex() {
        Ok(guard) => guard,
        Err(reason) => {
            let status = status_scoped(scope);
            let plan = build_reconciliation_plan(scope, &status);
            let spawn_failures = plan
                .iter()
                .map(|(cli, _)| InstallFailure {
                    cli: cli.name(),
                    reason: reason.clone(),
                })
                .collect();
            let missing = plan.iter().map(|(kind, _)| kind.name()).collect();
            return ReconciliationResult {
                plan,
                spawn_failures,
                status,
                missing,
            };
        }
    };

    // Status and planning happen after ownership is acquired so another WTA
    // process cannot invalidate the plan before mutations begin. Verification
    // remains under the same ownership for the same reason.
    // The marketplace belongs to the package lifecycle, not plugin enablement.
    // A disabled plugin still leaves its catalog registered with Copilot, which
    // loads that catalog even after an upgrade removes the old package folder.
    // Repair only the source path before opt-out-aware plugin planning; never
    // install, update or enable a plugin as part of this maintenance.
    let mut spawn_failures = Vec::new();
    if let Some(home) = home_dir() {
        let config_dir = std::env::var_os("COPILOT_HOME")
            .filter(|path| !path.is_empty())
            .map_or_else(|| home.join(".copilot"), PathBuf::from);
        let expected = expected_registration_dir_for(CliKind::Copilot);
        if let Err(error) = reconcile_copilot_marketplace(scope, &config_dir, expected.as_deref()) {
            spawn_failures.push(InstallFailure {
                cli: CliKind::Copilot.name(),
                reason: format!("failed to refresh the Copilot marketplace path: {error}"),
            });
        }
    }
    let pre_status = status_scoped(scope);
    let plan = build_reconciliation_plan(scope, &pre_status);
    spawn_failures.extend(if plan.is_empty() {
        Vec::new()
    } else if let Some(home) = home_dir() {
        apply_install_plan_locked(&plan, &home)
    } else {
        Vec::new()
    });
    let status = if plan.is_empty() {
        pre_status
    } else {
        status_scoped(scope)
    };
    let missing = build_reconciliation_plan(scope, &status)
        .iter()
        .map(|(kind, _)| kind.name())
        .collect();

    ReconciliationResult {
        plan,
        spawn_failures,
        status,
        missing,
    }
}

/// Keep an existing Copilot catalog usable even when Sessions is off.
/// Unlike hook reconciliation this never queries or mutates plugin enablement.
pub fn refresh_copilot_marketplace_path() -> Result<(), String> {
    let _mutation_guard = acquire_hook_mutation_mutex()?;
    let Some(home) = home_dir() else {
        return Ok(());
    };
    let config_dir = std::env::var_os("COPILOT_HOME")
        .filter(|path| !path.is_empty())
        .map_or_else(|| home.join(".copilot"), PathBuf::from);
    let expected = expected_registration_dir_for(CliKind::Copilot);
    reconcile_copilot_marketplace(
        CliScope::One(CliKind::Copilot),
        &config_dir,
        expected.as_deref(),
    )
    .map_err(|error| format!("failed to refresh the Copilot marketplace path: {error}"))
}

/// Per-CLI dispatch for the first-run install flow.
fn install_one(cli: CliKind, home: &Path) -> InstallOutcome {
    match cli {
        CliKind::Copilot => install_for_copilot(home),
        CliKind::Claude => install_for_claude(home),
        CliKind::Gemini => install_for_gemini(home),
        CliKind::Codex => install_for_codex(home),
        CliKind::OpenCode => install_for_opencode(home),
        CliKind::Antigravity => antigravity::install(home),
    }
}

// ---------------------------------------------------------------------------
// Per-CLI install flows
// ---------------------------------------------------------------------------

/// Whether the CLI's binary is currently resolvable on `PATH`.
///
/// This is the **sole "is the CLI installed" signal** for the per-CLI
/// install gates below. We deliberately do *not* additionally require
/// `~/.<cli>` to exist:
///
///   * **False negatives on fresh installs.** A user who just installed a
///     CLI but hasn't launched it yet won't have `~/.<cli>` populated
///     (Claude, Copilot, Codex, and Gemini all create their state dir
///     lazily on first run / first auth). Gating on the dir caused the
///     automatic reconciliation to silently no-op in that window, with only a
///     debug-level log explaining why.
///   * **False positives after uninstall.** Every supported CLI leaves
///     `~/.<cli>` behind on uninstall (logs, auth tokens, plugin state,
///     ...), so a dir-only check would fire "install hooks for X" even
///     on machines where X has been uninstalled.
///
/// `PATH` is the only signal that correctly answers both cases. The
/// downstream `<cli> plugin install` / `<cli> extensions install`
/// commands create whatever state dirs they need themselves, so we
/// don't need to pre-check for them.
///
/// Probing via `which::which` matches what [`status_for`] does
/// (`locate_binary` below), so detection stays consistent across status and
/// reconciliation.
fn cli_binary_on_path(cli: CliKind) -> bool {
    which::which(cli.executable()).is_ok()
}

/// Install hooks for Claude Code by spawning `claude plugin install`.
///
/// Always uses Claude Code's own plugin manager — never edits
/// `~/.claude/settings.json` directly. Letting Claude manage its own
/// settings preserves any unknown / user-managed fields the user may
/// have added.
///
/// Steps:
///   1. Strip any wta-tagged top-level `hooks` block left behind by
///      pre-plugin-install wta builds (so duplicate entries don't fire).
///   2. Resolve the static `claude/` bundle directory.
///   3. Spawn `claude plugin marketplace add <bundle>/claude`.
///   4. Spawn `claude plugin install wt-agent-hooks@wt-local`.
fn install_for_claude(home: &Path) -> InstallOutcome {
    if !cli_binary_on_path(CliKind::Claude) {
        tracing::debug!(
            target: "agent_hooks",
            "claude not on PATH; skipping hook install (CLI not installed)",
        );
        return InstallOutcome::Skipped;
    }
    // `~/.claude` may not exist yet on a freshly installed Claude Code
    // that the user hasn't launched. The downstream `claude plugin
    // install` will create it as needed; we only build the path here
    // for the legacy-settings cleanup pass below (which itself no-ops
    // when the file is missing — see
    // `cleanup_legacy_claude_hooks_noop_when_file_missing`).
    let claude_dir = home.join(".claude");

    // Cleanup: prior wta builds merged a tagged `hooks` block directly
    // into ~/.claude/settings.json. Now that we register the plugin via
    // `claude plugin install`, leaving that block in place would fire
    // each event twice — once from settings.json and once from the
    // plugin. Strip our entries on every startup.
    let settings_path = claude_dir.join("settings.json");
    if let Err(e) = cleanup_legacy_claude_hooks(&settings_path) {
        tracing::warn!(
            target: "agent_hooks",
            err = %e,
            path = %settings_path.display(),
            "failed to strip legacy wta hooks from settings.json; non-fatal",
        );
    }

    let bundle_dir = match bundle::resolve_cli_dir(CliKind::Claude) {
        Some(p) => p,
        None => {
            tracing::warn!(
                target: "agent_hooks",
                "no wt-agent-hooks/ bundle found next to wta.exe or in dev tree; \
                 skipping Claude plugin install (set WTA_HOOKS_BUNDLE_DIR to override)",
            );
            return InstallOutcome::Skipped;
        }
    };

    // Claude-specific WindowsApps workaround.
    //
    // `claude plugin install` ends up calling Node.js
    // `fs.cpSync(src, dst, { recursive: true })` to copy the plugin folder
    // into `~/.claude/plugins/`. On Windows, recursive `cpSync` does a
    // `realpathSync` + recursive `scandir` chain that fails with
    // `EPERM: operation not permitted, scandir '...'` against MSIX
    // package subtrees under `C:\Program Files\WindowsApps\<pkg>\...`,
    // even though normal users have `Read & Execute` on those paths
    // and other tools (`copilot plugin install`, `gemini extensions
    // install`) — which use a hand-rolled per-entry copy loop — work
    // fine from the same source.
    //
    // To sidestep the issue: when the resolved bundle source lives
    // under `\WindowsApps\` (i.e. we're running from a packaged
    // install), copy it into `%LOCALAPPDATA%\IntelligentTerminal\
    // hook-bundle-staging\claude\` and hand the staged path to Claude
    // instead. Dev-tree builds and `WTA_HOOKS_BUNDLE_DIR` overrides are
    // unaffected because the heuristic only fires for WindowsApps
    // paths.
    let staged_dir = maybe_stage_bundle_for_claude(&bundle_dir);
    let bundle_dir = staged_dir.as_deref().unwrap_or(&bundle_dir);

    let bundle_path = bundle_dir.to_string_lossy().into_owned();
    if let Err(e) = run_plugin_cli(
        "claude",
        &["plugin", "marketplace", "add", &bundle_path],
        "agent_hooks",
        &[],
    ) {
        tracing::warn!(
            target: "agent_hooks",
            err = %e,
            "claude plugin marketplace add failed; aborting plugin install",
        );
        return InstallOutcome::Failed(format!("claude plugin marketplace add failed: {e}"));
    }

    let plugin_ref = format!("{}@{}", PLUGIN_NAME, MARKETPLACE_NAME);
    if let Err(e) = run_plugin_cli(
        "claude",
        &["plugin", "install", &plugin_ref],
        "agent_hooks",
        &[],
    ) {
        tracing::warn!(
            target: "agent_hooks",
            err = %e,
            plugin = %plugin_ref,
            "claude plugin install failed",
        );
        return InstallOutcome::Failed(format!("claude plugin install {plugin_ref} failed: {e}"));
    }
    InstallOutcome::Installed
}

/// Install hooks for Codex CLI by spawning `codex plugin marketplace add`
/// followed by `codex plugin add`. Mirrors `install_for_claude` in shape.
///
/// Subcommand differences vs Claude:
///   * `codex plugin add` (not `install`)
///   * `codex plugin remove` (not `uninstall`) — used by `uninstall_for_codex`
///   * Marketplace metadata lives in `.agents/plugins/marketplace.json`
///     under the bundle root (not `.claude-plugin/marketplace.json`)
///
/// Trust step: after install, the user must run `/hooks` inside Codex
/// to trust the plugin before any events fire. That's documented in
/// the slice-C README; this function returns success on registration.
fn install_for_codex(_home: &Path) -> InstallOutcome {
    if !cli_binary_on_path(CliKind::Codex) {
        tracing::debug!(
            target: "agent_hooks",
            "codex not on PATH; skipping hook install (CLI not installed)",
        );
        return InstallOutcome::Skipped;
    }
    // Intentionally no `~/.codex` existence check: a freshly installed
    // Codex CLI may not have populated that dir yet, and `codex plugin
    // marketplace add` / `codex plugin add` create it as needed.

    let bundle_dir = match bundle::resolve_cli_dir(CliKind::Codex) {
        Some(p) => p,
        None => {
            tracing::warn!(
                target: "agent_hooks",
                "no wt-agent-hooks/codex bundle found next to wta.exe or in dev tree; \
                 skipping Codex plugin install (set WTA_HOOKS_BUNDLE_DIR to override)",
            );
            return InstallOutcome::Skipped;
        }
    };

    // Stage out of WindowsApps if necessary — Codex is Rust-native so it
    // shouldn't hit the cpSync EPERM that bites Claude, but staging is
    // cheap insurance and keeps the per-CLI install flow uniform.
    let staged_dir = maybe_stage_bundle_for_codex(&bundle_dir);
    let bundle_dir = staged_dir.as_deref().unwrap_or(&bundle_dir);

    let bundle_path = bundle_dir.to_string_lossy().into_owned();
    if let Err(e) = codex_marketplace_add(&bundle_path) {
        tracing::warn!(
            target: "agent_hooks",
            err = %e,
            "codex plugin marketplace add failed; aborting plugin install",
        );
        return InstallOutcome::Failed(format!("codex plugin marketplace add failed: {e}"));
    }

    let plugin_ref = format!("{}@{}", PLUGIN_NAME, MARKETPLACE_NAME);
    match run_plugin_cli("codex", &["plugin", "add", &plugin_ref], "agent_hooks", &[]) {
        Ok(()) => InstallOutcome::Installed,
        Err(e) => {
            tracing::warn!(
                target: "agent_hooks",
                err = %e,
                plugin = %plugin_ref,
                "codex plugin add failed",
            );
            InstallOutcome::Failed(format!("codex plugin add {plugin_ref} failed: {e}"))
        }
    }
}

/// `codex plugin marketplace add`, dropping a conflicting `wt-local`
/// registration first.
///
/// Codex refuses to repoint an existing marketplace — "marketplace 'wt-local'
/// is already added from a different source; remove it before adding this
/// source" — where Copilot's entry is rewritten in place beforehand and Claude
/// simply overwrites its own. That refusal is reached through the ordinary
/// install flow whenever an Intelligent Terminal upgrade has pruned the
/// package directory the old registration named: the status row reads
/// incomplete, the plan says `Install`, and the add then fails, leaving Codex
/// hooks broken with no path to recovery.
///
/// So do what the error asks. The registered root is read first rather than
/// matched out of stderr, because the wording is Codex's to change and the
/// listing is already parsed elsewhere. A registration that already names
/// `bundle_path` is left alone — removing and re-adding it would drop the
/// plugin's enabled state for no reason.
fn codex_marketplace_add(bundle_path: &str) -> Result<(), std::io::Error> {
    if let Some(registered) = codex_registered_marketplace_root() {
        if !paths_equivalent(Path::new(&registered), Path::new(bundle_path)) {
            tracing::info!(
                target: "agent_hooks",
                old = %registered,
                new = %bundle_path,
                "codex marketplace registered from another source; removing before re-adding",
            );
            // Best-effort: if the remove fails the add below reports the real
            // problem, and there is nothing better to do with the error here.
            let _ = run_plugin_cli(
                "codex",
                &["plugin", "marketplace", "remove", MARKETPLACE_NAME],
                "agent_hooks",
                &[
                    "not registered",
                    "not found",
                    "not configured",
                    "not installed",
                ],
            );
        }
    }
    run_plugin_cli(
        "codex",
        &["plugin", "marketplace", "add", bundle_path],
        "agent_hooks",
        &["already registered"],
    )
}

/// The directory Codex has `wt-local` registered against, per
/// `codex plugin marketplace list`. `None` when the listing can't be read or
/// carries no entry for us — both mean "nothing to repoint".
fn codex_registered_marketplace_root() -> Option<String> {
    let outcome = run_plugin_cli_capture("codex", &["plugin", "marketplace", "list"]).ok()?;
    if !outcome.success {
        return None;
    }
    let (registered, path) = parse_codex_marketplace_list(&outcome.stdout);
    if registered {
        path
    } else {
        None
    }
}

/// WindowsApps -> LOCALAPPDATA staging for Codex bundles. Mirrors
/// `maybe_stage_bundle_for_claude`; see that function's comment for
/// rationale.
fn maybe_stage_bundle_for_codex(source: &Path) -> Option<PathBuf> {
    if !is_under_windows_apps(source) {
        return None;
    }
    // Staging copy is transient cache → the `LocalCache\Local` root.
    let root = crate::runtime_paths::intelligent_terminal_local_root()?;
    let staged = root.join(STAGING_SUBDIR).join(CliKind::Codex.dir_name());
    match restage_bundle_dir(source, &staged) {
        Ok(()) => {
            tracing::info!(
                target: "agent_hooks",
                source = %source.display(),
                staged = %staged.display(),
                "restaged codex bundle out of WindowsApps",
            );
            Some(staged)
        }
        Err(e) => {
            tracing::warn!(
                target: "agent_hooks",
                err = %e,
                source = %source.display(),
                staged = %staged.display(),
                "failed to restage codex bundle out of WindowsApps; using original path",
            );
            None
        }
    }
}

/// Install hooks for Copilot CLI by spawning `copilot plugin install`.
fn install_for_copilot(home: &Path) -> InstallOutcome {
    if !cli_binary_on_path(CliKind::Copilot) {
        tracing::debug!(
            target: "copilot_hooks",
            "copilot not on PATH; skipping hook install (CLI not installed)",
        );
        return InstallOutcome::Skipped;
    }
    // `~/.copilot` may not exist yet on a freshly installed Copilot CLI
    // that the user hasn't launched. `copilot plugin install` creates
    // it as needed; we only build the path here for the stale-marketplace
    // cleanup and `_direct` sweep below (both of which no-op when their
    // targets are missing — see
    // `cleanup_stale_copilot_marketplace_noop_when_file_missing`).
    let copilot_dir = home.join(".copilot");

    let bundle_dir = match bundle::resolve_cli_dir(CliKind::Copilot) {
        Some(p) => p,
        None => {
            tracing::warn!(
                target: "copilot_hooks",
                "no wt-agent-hooks/ bundle found next to wta.exe or in dev tree; \
                 skipping Copilot plugin install (set WTA_HOOKS_BUNDLE_DIR to override)",
            );
            return InstallOutcome::Skipped;
        }
    };

    // Cleanup (issue #21): pre-staging-refactor wta builds, moved/deleted
    // worktrees, renamed dev clones, or stale `WTA_HOOKS_BUNDLE_DIR` values
    // can all leave an `extraKnownMarketplaces["wt-local"]` entry whose
    // `source.path` no longer matches the bundle we resolved this run.
    // `copilot plugin marketplace add` is silently a no-op when the entry
    // already exists, so without this cleanup the stale path persists
    // forever and the new bundle never registers. Rewrite the path field
    // in place; Copilot's loader uses whatever string lives there.
    let settings_path = copilot_dir.join("settings.json");
    if let Err(e) = cleanup_stale_copilot_marketplace(&settings_path, &bundle_dir) {
        tracing::warn!(
            target: "copilot_hooks",
            err = %e,
            path = %settings_path.display(),
            "failed to clean up stale wt-local marketplace entry; non-fatal",
        );
    }

    let bundle_path = bundle_dir.to_string_lossy().into_owned();
    // copilot plugin marketplace add exits 1 with stderr "Marketplace
    // \"wt-local\" already registered" when re-run — match that
    // substring (per #17's idempotency probe) to keep startup install
    // idempotent. copilot plugin install is already exit-0 idempotent.
    if let Err(e) = run_plugin_cli(
        "copilot",
        &["plugin", "marketplace", "add", &bundle_path],
        "copilot_hooks",
        &["already registered"],
    ) {
        tracing::warn!(
            target: "copilot_hooks",
            err = %e,
            "copilot plugin marketplace add failed; aborting plugin install",
        );
        return InstallOutcome::Failed(format!("copilot plugin marketplace add failed: {e}"));
    }

    let plugin_ref = format!("{}@{}", PLUGIN_NAME, MARKETPLACE_NAME);
    if let Err(e) = run_plugin_cli(
        "copilot",
        &["plugin", "install", &plugin_ref],
        "copilot_hooks",
        &[],
    ) {
        tracing::warn!(
            target: "copilot_hooks",
            err = %e,
            plugin = %plugin_ref,
            "copilot plugin install failed",
        );
        return InstallOutcome::Failed(format!("copilot plugin install {plugin_ref} failed: {e}"));
    }

    // Round-7 cleanup: a previous wta wrote files to `_direct/` (which
    // Copilot rejected as an invalid marketplace name). Remove the stale
    // folder so users don't see two copies of the plugin on disk.
    let stale = copilot_dir.join("installed-plugins").join("_direct");
    if stale.is_dir() {
        if let Err(e) = fs::remove_dir_all(&stale) {
            tracing::warn!(
                target: "copilot_hooks",
                err = %e,
                path = %stale.display(),
                "failed to remove stale _direct folder; non-fatal",
            );
        } else {
            tracing::info!(
                target: "copilot_hooks",
                path = %stale.display(),
                "removed stale _direct plugin folder",
            );
        }
    }
    InstallOutcome::Installed
}

/// Install hooks for Gemini CLI by spawning `gemini extensions install`.
fn install_for_gemini(_home: &Path) -> InstallOutcome {
    if !cli_binary_on_path(CliKind::Gemini) {
        tracing::debug!(
            target: "gemini_hooks",
            "gemini not on PATH; skipping hook install (CLI not installed)",
        );
        return InstallOutcome::Skipped;
    }

    // Intentionally no `~/.gemini` existence check: a freshly installed
    // Gemini CLI may not have populated that dir yet, and `gemini
    // extensions install` creates it as needed.

    let bundle_dir = match bundle::resolve_cli_dir(CliKind::Gemini) {
        Some(p) => p,
        None => {
            tracing::warn!(
                target: "gemini_hooks",
                "no wt-agent-hooks/ bundle found next to wta.exe or in dev tree; \
                 skipping Gemini extension install (set WTA_HOOKS_BUNDLE_DIR to override)",
            );
            return InstallOutcome::Skipped;
        }
    };

    let bundle_path = bundle_dir.to_string_lossy().into_owned();
    // `--consent --skip-settings`: defuse Gemini 0.41.2's interactive
    // security-consent and config-on-install prompts. Without them,
    // `gemini extensions install` blocks on stdin and a background
    // install (e.g. from FRE or automatic reconciliation)
    // hangs the timeout. Verified by manual probe in #17.
    //
    // `GEMINI_CLI_TRUST_WORKSPACE=true`: Gemini 0.41.2 also gates
    // `extensions install` behind a *folder-trust* prompt that
    // `--consent` does NOT cover ("Do you trust the files in this
    // folder? [y/N]"). Without this, the install hangs on stdin and
    // a scoped Terminal reconciliation attempt times out at 60s
    // (issue: install_for_gemini timed out in wta-install-hooks.<date>.log
    // after Claude + Copilot succeeded). The `--skip-trust` flag is
    // top-level only and isn't accepted on the `extensions install`
    // subcommand, so we use the env-var form Gemini documents for
    // headless / automated environments. See:
    // https://geminicli.com/docs/cli/trusted-folders/#headless-and-automated-environments
    //
    // Idempotency / libuv-crash tolerance: `gemini extensions install`
    // exits 1 with stderr "Extension \"wt-agent-hooks\" is already
    // installed. Please uninstall it first." when the extension is
    // already present — match on `already installed` to convert that
    // to success. Additionally, on a *fresh* install Gemini CLI 0.41.2
    // prints `Extension "wt-agent-hooks" installed successfully and
    // enabled.` and then the Node/libuv runtime aborts with
    // `Assertion failed: !(handle->flags & UV_HANDLE_CLOSING)` and
    // exit code `0xC0000409`. The extension files are already on disk
    // at that point, so match the success line to avoid a misleading
    // `gemini extensions install failed` warning in the trace log.
    match run_plugin_cli_with_env(
        "gemini",
        &[
            "extensions",
            "install",
            &bundle_path,
            "--consent",
            "--skip-settings",
        ],
        &[("GEMINI_CLI_TRUST_WORKSPACE", "true")],
        "gemini_hooks",
        &["already installed", "installed successfully and enabled"],
    ) {
        Ok(()) => InstallOutcome::Installed,
        Err(e) => {
            tracing::warn!(
                target: "gemini_hooks",
                err = %e,
                "gemini extensions install failed",
            );
            InstallOutcome::Failed(format!("gemini extensions install failed: {e}"))
        }
    }
}

fn opencode_plugins_dir(home: &Path) -> PathBuf {
    let xdg_config_home = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from);
    opencode_plugins_dir_from(home, xdg_config_home.as_deref())
}

fn opencode_plugins_dir_from(home: &Path, xdg_config_home: Option<&Path>) -> PathBuf {
    xdg_config_home
        .map(Path::to_path_buf)
        .unwrap_or_else(|| home.join(".config"))
        .join("opencode")
        .join("plugins")
}

fn opencode_support_dir(home: &Path) -> PathBuf {
    opencode_plugins_dir(home).join(OPENCODE_SUPPORT_DIR)
}

#[cfg(test)]
fn copy_opencode_bundle(source: &Path, home: &Path) -> std::io::Result<()> {
    opencode::copy_bundle(source, home, opencode::ApiVariant::V1)
}

fn install_for_opencode(home: &Path) -> InstallOutcome {
    opencode::install(home)
}

// ---------------------------------------------------------------------------
// Public read-only status entry point (Track 2 / #18)
// ---------------------------------------------------------------------------

/// Build a [`StatusReport`] describing the current install state for
/// every supported CLI under the user's home directory. Side-effect
/// free: spawns CLIs in read-only mode and stats files; never writes.
pub fn status() -> StatusReport {
    status_scoped(CliScope::All)
}

/// Same as [`status`] but only inspects CLIs in `scope`. Used by
/// `run_hooks_install` to avoid spawning `claude`/`gemini` query
/// subprocesses when the install was scoped to a single CLI — those
/// spawns are ~1-3s of Node startup each (verified in
/// `wta-install-hooks.<date>.log` against a `--cli copilot` install) and add
/// nothing to the verification of a Copilot-only install.
///
/// CLIs that aren't `scope.includes(...)`d get a stub `CliStatus`
/// (everything `false`/`None`) so callers can still iterate
/// `report.clis` uniformly without indexing tricks; the field
/// `binary_on_path` being `false` is indistinguishable from "the CLI
/// isn't on this machine", which is the correct semantics — we know
/// nothing because we didn't ask.
pub fn status_scoped(scope: CliScope) -> StatusReport {
    let home = home_dir();
    StatusReport {
        schema_version: STATUS_SCHEMA_VERSION,
        clis: CliKind::ALL
            .iter()
            .map(|k| {
                if scope.includes(*k) {
                    status_for(*k, home.as_deref())
                } else {
                    CliStatus::stub_skipped(*k)
                }
            })
            .collect(),
        bundle_source: bundle::resolve_source(),
    }
}

fn status_for(cli: CliKind, home: Option<&Path>) -> CliStatus {
    let (on_path, bin_path) = locate_binary(cli);
    let mut out = match cli {
        CliKind::Copilot => copilot_status(on_path, bin_path, home),
        CliKind::Claude => claude_status(on_path, bin_path, home),
        CliKind::Gemini => gemini_status(on_path, bin_path, home),
        CliKind::Codex => codex_status(on_path, bin_path, home),
        CliKind::OpenCode => opencode_status(on_path, bin_path, home),
        CliKind::Antigravity => antigravity::status(on_path, bin_path, home),
    };
    if cli == CliKind::OpenCode {
        opencode::apply_compatibility(&mut out, home);
    }
    // Read unconditionally: the bundle version is the only half of the
    // comparison that still means something when nothing is installed
    // ("`hooks install` would give you 0.1.5").
    out.bundle_version = read_bundled_version(cli).map(|v| v.to_string());
    // The per-CLI query above already answered this for the CLIs whose
    // listing carries a version. For the rest — and for every path that fell
    // back to fs heuristics because the CLI wouldn't answer — read it off
    // disk instead of spawning the CLI a second time.
    if out.plugin_installed && out.installed_version.is_none() {
        out.installed_version = installed_version_from_disk(cli, home).map(|v| v.to_string());
    }
    out
}

/// Read the installed hook version from the CLI's own on-disk records.
///
/// Spawn-free by design. `status` already pays for one CLI query per CLI
/// (~1-3s of Node startup for Claude/Copilot/Gemini); a second query issued
/// purely to learn a version number would roughly double the wall-clock of
/// `wta hooks status`, which is the command people run *because* something is
/// already slow or broken.
///
/// `None` whenever the version can't be established — callers render that as
/// "unknown", never as an error.
fn installed_version_from_disk(cli: CliKind, home: Option<&Path>) -> Option<Version> {
    let home = home?;
    match cli {
        CliKind::Copilot => read_installed_copilot_any(home).ok().flatten()?.version,
        CliKind::Gemini => read_installed_gemini(home).ok().flatten()?.version,
        CliKind::OpenCode => read_installed_opencode(home).ok().flatten()?.version,
        CliKind::Antigravity => antigravity::installed(home).ok().flatten()?.version,
        // Claude and Codex both unpack into `<cache>/<plugin>/<version>/`.
        CliKind::Claude => newest_live_cached_version(&claude_plugin_cache_dir(home)),
        CliKind::Codex => newest_live_cached_version(&codex_plugin_cache_dir(home)),
    }
}

/// State of a *live* Copilot plugin, read from the marketplace directory it
/// is registered against.
///
/// Installing from a local marketplace directory makes Copilot load the plugin
/// live: nothing is copied and no entry lands in `config.json`'s
/// `installedPlugins`, so [`read_installed_copilot`] finds nothing at all. The
/// version in effect is whatever `plugin.json` under the registered directory
/// says right now — which is also what makes it worth reporting, because a
/// registration pointing at a stale worktree really is running a different
/// version from the bundle this wta ships.
///
/// `None` when the registration doesn't resolve to a readable manifest, so a
/// pruned directory falls through to the copied record rather than masking it.
fn read_live_copilot(home: &Path) -> Option<InstalledInfo> {
    let (dir, version) = copilot_live_registration(copilot_marketplace_info(home))?;
    Some(InstalledInfo {
        version: Some(version),
        enabled: copilot_plugin_enabled(home),
        loads_live: true,
        registered_source: Some(dir),
        gemini_source: None,
        gemini_type: None,
    })
}

fn copilot_live_registration(info: MarketplaceInfo) -> Option<(PathBuf, Version)> {
    if !info.valid {
        return None;
    }
    let dir = PathBuf::from(info.path?);
    let version = read_version_field(&dir.join(PLUGIN_NAME).join("plugin.json"))?;
    Some((dir, version))
}

/// Whether `~/.copilot/settings.json` has our plugin switched on.
///
/// A live plugin records enablement here rather than on an `installedPlugins`
/// entry. `copilot plugin install` writes the entry as `true` on its own —
/// verified against CLI 1.0.81-9 with a fresh profile, where `marketplace add`
/// alone leaves no `enabledPlugins` key and the install adds one without any
/// toggle. Defaulting a missing key to enabled here is tolerance for a future
/// CLI that stops writing it, not a claim that the key is normally absent:
/// [`read_stale_live_copilot`] relies on the entry to tell an install from a
/// marketplace that was only ever registered.
fn copilot_plugin_enabled(home: &Path) -> bool {
    let path = home.join(".copilot").join("settings.json");
    let Ok(text) = fs::read_to_string(&path) else {
        return true;
    };
    let Ok(v) = serde_json::from_str::<Value>(&strip_jsonc_line_comments(&text)) else {
        return true;
    };
    v.get("enabledPlugins")
        .and_then(|m| m.get(format!("{}@{}", PLUGIN_NAME, MARKETPLACE_NAME)))
        .and_then(Value::as_bool)
        .unwrap_or(true)
}

/// Highest version directory under a plugin cache root that is still live.
///
/// Superseded versions are not deleted at upgrade time — Claude leaves the old
/// directory in place and drops an `.orphaned_at` marker inside it. Taking the
/// plain maximum would therefore keep reporting a version the CLI stopped
/// loading (a real machine here had 0.1.4 through 0.1.7 side by side, three of
/// them orphaned).
fn newest_live_cached_version(plugin_cache_dir: &Path) -> Option<Version> {
    let entries = fs::read_dir(plugin_cache_dir).ok()?;
    entries
        .flatten()
        .filter(|e| {
            let path = e.path();
            path.is_dir() && !path.join(".orphaned_at").exists()
        })
        .filter_map(|e| {
            let name = e.file_name();
            name.to_str()?.parse::<Version>().ok()
        })
        .max()
}

fn claude_plugin_cache_dir(home: &Path) -> PathBuf {
    home.join(".claude")
        .join("plugins")
        .join("cache")
        .join(MARKETPLACE_NAME)
        .join(PLUGIN_NAME)
}

fn codex_plugin_cache_dir(home: &Path) -> PathBuf {
    home.join(".codex")
        .join("plugins")
        .join("cache")
        .join(MARKETPLACE_NAME)
        .join(PLUGIN_NAME)
}

fn locate_binary(cli: CliKind) -> (bool, Option<String>) {
    if cli == CliKind::OpenCode {
        let path = crate::agent_check::find_exe("opencode");
        return (path.is_some(), path);
    }
    match which::which(cli.executable()) {
        Ok(p) => (true, Some(p.display().to_string())),
        Err(_) => (false, None),
    }
}

fn copilot_status(on_path: bool, bin_path: Option<String>, home: Option<&Path>) -> CliStatus {
    let mut out = CliStatus {
        name: CliKind::Copilot.name(),
        binary_on_path: on_path,
        binary_path: bin_path,
        marketplace_registered: false,
        marketplace_path: None,
        marketplace_path_valid: false,
        plugin_installed: false,
        plugin_enabled: false,
        installed_version: None,
        bundle_version: None,
        detection_fallback: None,
    };
    if !on_path {
        // CLI not present — fall back to fs check so we still report
        // install state from a prior run.
        copilot_fs_fallback(&mut out, home);
        populate_marketplace_path(&mut out, CliKind::Copilot, home);
        return out;
    }

    // Spawn both read-only queries on threads. Both are pure reads of
    // `~/.copilot/` — `plugin list` and `plugin marketplace list` neither
    // mutate state nor lock files, and Windows opens these for shared
    // read by default. Running them concurrently cuts wall-clock from
    // ~2.8s (serial — each is a cold Node CLI startup) to ~1.5s on a
    // dev box; the peak memory cost is ~150 MB extra for the brief
    // window both Node processes are live. The two `tracing::info!`
    // lines they emit may interleave in `wta-install-hooks.<date>.log` (each
    // line stays atomic — `tracing` synchronizes per-event), but the
    // log payload is unambiguous because each carries its own
    // `args=` field.
    let plugin_handle = spawn_plugin_cli_query("copilot", "plugin-list", &["plugin", "list"]);
    let mkt_handle = spawn_plugin_cli_query(
        "copilot",
        "marketplace-list",
        &["plugin", "marketplace", "list"],
    );

    // 1. plugin list (text — Copilot 1.0.44-2 has no --json).
    let plugin_presence = join_or_run_plugin_cli(plugin_handle, "copilot", &["plugin", "list"])
        .filter(|o| o.success)
        .map(|o| parse_copilot_plugin_list(&o.stdout));
    // 2. marketplace list (text).
    let mkt_ok = join_or_run_plugin_cli(mkt_handle, "copilot", &["plugin", "marketplace", "list"])
        .filter(|o| o.success)
        .map(|o| parse_copilot_marketplace_list(&o.stdout));

    if let (Some(p), Some(m)) = (plugin_presence, mkt_ok) {
        out.apply_presence(p, m);
    } else {
        copilot_fs_fallback(&mut out, home);
    }

    populate_marketplace_path(&mut out, CliKind::Copilot, home);
    out
}

fn copilot_fs_fallback(out: &mut CliStatus, home: Option<&Path>) {
    out.detection_fallback = Some("fs");
    let Some(home) = home else { return };

    // Source of truth is `~/.copilot/config.json`. The
    // `installed-plugins/<marketplace>/<plugin>/` directory may exist
    // empty (Copilot lazy-populates the cache_path), so a pure
    // file-existence check there gives false negatives. Parse the
    // JSON (Copilot writes JSONC with leading `//` banner comments —
    // strip those before handing to serde_json) and look for our
    // entry.
    let config_path = home.join(".copilot").join("config.json");
    if let Ok(text) = fs::read_to_string(&config_path) {
        let stripped = strip_jsonc_line_comments(&text);
        if let Ok(v) = serde_json::from_str::<Value>(&stripped) {
            if let Some(present) = copilot_config_lookup(&v) {
                out.plugin_installed = present.installed;
                out.plugin_enabled = present.enabled;
                out.marketplace_registered = present.marketplace_registered;
                return;
            }
        }
    }

    // Last-resort heuristic for very old layouts: just check the
    // marketplace folder exists. Not as accurate as the JSON path,
    // but better than reporting a clean "not installed" when the
    // config file is unreadable.
    let marketplace_dir = home
        .join(".copilot")
        .join("installed-plugins")
        .join(MARKETPLACE_NAME);
    let any = marketplace_dir.is_dir();
    out.plugin_installed = any;
    out.plugin_enabled = any;
    out.marketplace_registered = any;
}

/// Inspect `~/.copilot/config.json` for our plugin / marketplace.
///
/// Real shape (Copilot CLI 1.0.44-2):
/// ```jsonc
/// {
///   "installedPlugins": [
///     { "name": "wt-agent-hooks", "marketplace": "wt-local",
///       "version": "0.1.0", "enabled": true,
///       "cache_path": "..." }
///   ],
///   "extraKnownMarketplaces": { "wt-local": { ... } }
/// }
/// ```
///
/// `extraKnownMarketplaces` may be an object keyed by marketplace name
/// or an array — accept either shape so we don't fall over on a future
/// schema change.
fn copilot_config_lookup(v: &Value) -> Option<CopilotConfigState> {
    let plugin = v
        .get("installedPlugins")
        .and_then(|x| x.as_array())
        .into_iter()
        .flatten()
        .find(|e| {
            e.get("name").and_then(|n| n.as_str()) == Some(PLUGIN_NAME)
                && e.get("marketplace").and_then(|n| n.as_str()) == Some(MARKETPLACE_NAME)
        });

    let marketplace_registered = match v.get("extraKnownMarketplaces") {
        Some(Value::Object(map)) => map.contains_key(MARKETPLACE_NAME),
        Some(Value::Array(arr)) => arr
            .iter()
            .any(|e| e.get("name").and_then(|n| n.as_str()) == Some(MARKETPLACE_NAME)),
        _ => false,
    };

    Some(CopilotConfigState {
        installed: plugin.is_some() || marketplace_registered,
        enabled: plugin
            .and_then(|p| p.get("enabled"))
            .and_then(|x| x.as_bool())
            .unwrap_or(plugin.is_some()),
        marketplace_registered: marketplace_registered || plugin.is_some(),
    })
}

#[derive(Debug, Clone, Copy)]
struct CopilotConfigState {
    installed: bool,
    enabled: bool,
    marketplace_registered: bool,
}

/// Strip `//` line comments outside of strings. Copilot CLI's
/// `config.json` is JSONC — it carries a "// User settings belong in
/// settings.json." banner that strict serde_json refuses. This is the
/// minimum normalization needed; we don't try to handle `/* ... */`
/// block comments because Copilot doesn't emit them.
///
/// Tracks an in-string flag so a `//` literal inside a JSON string
/// (e.g. a `"https://..."` URL) isn't accidentally treated as the
/// start of a comment.
fn strip_jsonc_line_comments(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut in_string = false;
    let mut escaped = false;
    let chars: Vec<char> = input.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if in_string {
            out.push(c);
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == '"' {
                in_string = false;
            }
            i += 1;
            continue;
        }
        if c == '"' {
            in_string = true;
            out.push(c);
            i += 1;
            continue;
        }
        if c == '/' && i + 1 < chars.len() && chars[i + 1] == '/' {
            // Skip until newline.
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
            continue;
        }
        out.push(c);
        i += 1;
    }
    out
}

fn claude_status(on_path: bool, bin_path: Option<String>, home: Option<&Path>) -> CliStatus {
    let mut out = CliStatus {
        name: CliKind::Claude.name(),
        binary_on_path: on_path,
        binary_path: bin_path,
        marketplace_registered: false,
        marketplace_path: None,
        marketplace_path_valid: false,
        plugin_installed: false,
        plugin_enabled: false,
        installed_version: None,
        bundle_version: None,
        detection_fallback: None,
    };
    if !on_path {
        claude_fs_fallback(&mut out, home);
        populate_marketplace_path(&mut out, CliKind::Claude, home);
        return out;
    }

    // Spawn both read-only queries on threads (see the equivalent
    // pattern in `copilot_status` for the full rationale: pure reads,
    // no shared state, ~2-3s wall-clock saved when Node CLI startup
    // dominates). `Builder::spawn` failures fall back to serial
    // execution via `join_or_run_plugin_cli`.
    let plugin_handle =
        spawn_plugin_cli_query("claude", "plugin-list", &["plugin", "list", "--json"]);
    let mkt_handle = spawn_plugin_cli_query(
        "claude",
        "marketplace-list",
        &["plugin", "marketplace", "list", "--json"],
    );

    let plugin_json =
        join_or_run_plugin_cli(plugin_handle, "claude", &["plugin", "list", "--json"])
            .filter(|o| o.success)
            .and_then(|o| parse_claude_plugin_list_json(&o.stdout));
    let mkt_json = join_or_run_plugin_cli(
        mkt_handle,
        "claude",
        &["plugin", "marketplace", "list", "--json"],
    )
    .filter(|o| o.success)
    .and_then(|o| parse_claude_marketplace_list_json(&o.stdout));

    if let (Some(p), Some(m)) = (plugin_json, mkt_json) {
        out.apply_presence(p, m);
    } else {
        claude_fs_fallback(&mut out, home);
    }
    populate_marketplace_path(&mut out, CliKind::Claude, home);
    out
}

fn claude_fs_fallback(out: &mut CliStatus, home: Option<&Path>) {
    out.detection_fallback = Some("fs");
    let Some(home) = home else { return };
    // Mirrors AIAgentsViewModel.cpp _IsClaudeHookInstalled: marketplace
    // entry recorded by Claude AND a plugin install dir on disk.
    let known_path = home
        .join(".claude")
        .join("plugins")
        .join("known_marketplaces.json");
    let marketplace_known = fs::read_to_string(&known_path)
        .map(|t| t.contains("\"wt-local\""))
        .unwrap_or(false);
    // Claude copies the plugin into ~/.claude/plugins/cache/<marketplace>/
    // <plugin>/<version>/ at install time; presence of any version dir is
    // a good fs-only "is installed" signal.
    let plugin_cache_root = claude_plugin_cache_dir(home);
    let plugin_dir_exists = plugin_cache_root
        .read_dir()
        .map(|mut iter| iter.next().is_some())
        .unwrap_or(false);
    let installed = marketplace_known && plugin_dir_exists;
    out.plugin_installed = installed;
    out.plugin_enabled = installed;
    out.marketplace_registered = marketplace_known;
}

fn gemini_status(on_path: bool, bin_path: Option<String>, home: Option<&Path>) -> CliStatus {
    let mut out = CliStatus {
        name: CliKind::Gemini.name(),
        binary_on_path: on_path,
        binary_path: bin_path,
        // Gemini has no marketplace concept — extensions install from
        // path/git directly. Report `true` whenever the extension is
        // installed so diagnostics can render a uniform row.
        marketplace_registered: false,
        marketplace_path: None,
        marketplace_path_valid: false,
        plugin_installed: false,
        plugin_enabled: false,
        installed_version: None,
        bundle_version: None,
        detection_fallback: None,
    };
    if !on_path {
        gemini_fs_fallback(&mut out, home);
        populate_marketplace_path(&mut out, CliKind::Gemini, home);
        return out;
    }

    match run_plugin_cli_capture("gemini", &["extensions", "list", "-o", "json"]) {
        Ok(o) if o.success => {
            // Gemini CLI 0.41.2 emits the JSON payload to **stderr**
            // (with stdout empty). Try stdout first, then stderr — be
            // defensive in case future versions move it back.
            let payload = if !o.stdout.trim().is_empty() {
                &o.stdout
            } else {
                &o.stderr
            };
            if let Some(p) = parse_gemini_extensions_list_json(payload) {
                out.plugin_installed = p.installed;
                out.plugin_enabled = p.enabled;
                out.installed_version = p.version.map(|v| v.to_string());
                out.marketplace_registered = p.installed;
                populate_marketplace_path(&mut out, CliKind::Gemini, home);
                return out;
            }
            gemini_fs_fallback(&mut out, home);
        }
        Ok(_) | Err(_) => gemini_fs_fallback(&mut out, home),
    }
    populate_marketplace_path(&mut out, CliKind::Gemini, home);
    out
}

fn gemini_fs_fallback(out: &mut CliStatus, home: Option<&Path>) {
    out.detection_fallback = Some("fs");
    let Some(home) = home else { return };
    let ext_dir = gemini_extension_dir(home);
    let installed = ext_dir.is_dir() && ext_dir.join("gemini-extension.json").is_file();
    out.plugin_installed = installed;
    out.plugin_enabled = installed;
    out.marketplace_registered = installed;
}

// ---- marketplace-path probe (#25) ------------------------------------------
//
// `marketplace_registered` only attests that the CLI knows about our
// `wt-local` marketplace by name. Issue #25's symptom: when a user removes
// the worktree the Copilot/Claude marketplace was registered against,
// `marketplace_registered` stays `true` (because the entry in
// `extraKnownMarketplaces` / `known_marketplaces.json` is still there)
// while every subsequent `<cli> plugin install` silently fails with
// "source path does not exist".
//
// To let downstream consumers (`wta hooks status`, `Verify-AgentHooks.ps1`)
// detect that drift, we surface:
//
//   * `marketplace_path`        — the registered `source.path`
//   * `marketplace_path_valid`  — `true` when that path is still usable
//
// For `directory`-shaped sources, validity is `Path::is_dir`. For
// `github`-shaped sources (e.g. `superpowers-marketplace`), validity is
// not a local-filesystem property — we report `valid: true, path: None`.
// For Gemini, which has no marketplace concept, the equivalent location
// is the per-extension install directory under `~/.gemini/extensions/`.

/// Resolved marketplace registration info for our `wt-local` marketplace
/// on a given CLI. `path` is the registered local source path (only set
/// for `directory`-shaped sources); `valid` is the path-validity bit
/// described in [`CliStatus::marketplace_path_valid`].
#[derive(Debug, Clone, Default)]
struct MarketplaceInfo {
    path: Option<String>,
    valid: bool,
}

/// Populate `marketplace_path` / `marketplace_path_valid` on `out` from
/// the CLI's on-disk source-of-truth file. Side-effect free; missing /
/// unreadable files leave the defaults (`None` / `false`) in place.
fn populate_marketplace_path(out: &mut CliStatus, cli: CliKind, home: Option<&Path>) {
    if let Some(recorded) = out.marketplace_path.as_deref() {
        // The CLI itself already named the registered root. Its answer wins:
        // for Codex the fallback reader below can only see the plugin cache
        // directory, which is not the registration this field documents, and
        // overwriting the CLI's answer with it loses the one path that says
        // where the plugin was installed from.
        out.marketplace_path_valid = Path::new(recorded).is_dir();
        return;
    }
    let Some(home) = home else { return };
    let info = match cli {
        CliKind::Copilot => copilot_marketplace_info(home),
        CliKind::Claude => claude_marketplace_info(home),
        CliKind::Gemini => gemini_marketplace_info(home),
        CliKind::Codex => codex_marketplace_info(home),
        CliKind::OpenCode => opencode_marketplace_info(home),
        CliKind::Antigravity => {
            let status = antigravity::status(false, None, Some(home));
            MarketplaceInfo {
                path: status.marketplace_path,
                valid: status.marketplace_path_valid,
            }
        }
    };
    out.marketplace_path = info.path;
    out.marketplace_path_valid = info.valid;
}

/// Read `~/.copilot/settings.json` and locate the `wt-local` entry under
/// `extraKnownMarketplaces`. Settings.json is JSONC-tolerant in older
/// Copilot builds, so strip `//` line comments before parsing.
fn copilot_marketplace_info(home: &Path) -> MarketplaceInfo {
    let settings_path = home.join(".copilot").join("settings.json");
    let Ok(text) = fs::read_to_string(&settings_path) else {
        return MarketplaceInfo::default();
    };
    let stripped = strip_jsonc_line_comments(&text);
    let Ok(v) = serde_json::from_str::<Value>(&stripped) else {
        return MarketplaceInfo::default();
    };
    copilot_marketplace_from_settings(&v)
}

fn copilot_marketplace_from_settings(settings: &Value) -> MarketplaceInfo {
    let entry = settings
        .get("extraKnownMarketplaces")
        .and_then(|x| x.as_object())
        .and_then(|m| m.get(MARKETPLACE_NAME));
    match entry {
        Some(e) => classify_marketplace_source(e.get("source")),
        None => MarketplaceInfo::default(),
    }
}

/// Read `~/.claude/plugins/known_marketplaces.json` and locate the
/// `wt-local` entry. The file is strict JSON in Claude Code 2.1.x, so
/// no JSONC normalization is needed.
fn claude_marketplace_info(home: &Path) -> MarketplaceInfo {
    let known_path = home
        .join(".claude")
        .join("plugins")
        .join("known_marketplaces.json");
    let Ok(text) = fs::read_to_string(&known_path) else {
        return MarketplaceInfo::default();
    };
    let Ok(v) = serde_json::from_str::<Value>(&text) else {
        return MarketplaceInfo::default();
    };
    let entry = v.as_object().and_then(|m| m.get(MARKETPLACE_NAME));
    match entry {
        Some(e) => classify_marketplace_source(e.get("source")),
        None => MarketplaceInfo::default(),
    }
}

/// Gemini has no marketplace registry — the `~/.gemini/extensions/wt-agent-hooks/`
/// directory is the install location, the source path, and the validity
/// signal all rolled into one. Report it as the marketplace path so the
/// Diagnostics and the verify script can render a uniform row across all three
/// CLIs.
fn gemini_marketplace_info(home: &Path) -> MarketplaceInfo {
    let ext_dir = gemini_extension_dir(home);
    if ext_dir.is_dir() {
        MarketplaceInfo {
            path: Some(ext_dir.display().to_string()),
            valid: true,
        }
    } else {
        MarketplaceInfo::default()
    }
}

/// Classify a `source` JSON value (the inner object stored under each
/// marketplace entry's `"source"` key) into a [`MarketplaceInfo`]:
///
///   * `{ "source": "directory", "path": "..." }` — read `path`, validity
///     is `Path::is_dir`.
///   * `{ "source": "github", ... }` — no local path applies; report
///     `valid: true` so consumers don't false-positive a "broken" status.
///   * Unknown / missing `source` kind — registered-but-unknown shape;
///     report `valid: true` so we don't punish forward-compatible source
///     kinds we haven't taught about yet.
///   * `None` — no entry at all; defaults (`None` / `false`).
fn classify_marketplace_source(source: Option<&Value>) -> MarketplaceInfo {
    let Some(source) = source else {
        return MarketplaceInfo::default();
    };
    let kind = source.get("source").and_then(|x| x.as_str()).unwrap_or("");
    match kind {
        "directory" => {
            let path = source
                .get("path")
                .and_then(|x| x.as_str())
                .map(String::from);
            let valid = path
                .as_deref()
                .map(|p| Path::new(p).is_dir())
                .unwrap_or(false);
            MarketplaceInfo { path, valid }
        }
        "github" => MarketplaceInfo {
            path: None,
            valid: true,
        },
        _ => MarketplaceInfo {
            path: None,
            valid: true,
        },
    }
}

// ---- output parsers --------------------------------------------------------

/// Search Copilot's `plugin list` output for our entry and enabled state.
/// Looks for `wt-agent-hooks@wt-local` and honors the `[disabled]` suffix —
/// deliberately ignores the leading bullet character because Node-based
/// CLIs on Windows often emit UTF-8 bytes that get reinterpreted as
/// cp850/cp1252 when stdout is not connected to a TTY (so the real `•`
/// can show up as garbage).
fn parse_copilot_plugin_list(stdout: &str) -> PluginPresence {
    let needle = format!("{}@{}", PLUGIN_NAME, MARKETPLACE_NAME);
    let entry = stdout.lines().find(|line| line.contains(&needle));
    PluginPresence {
        installed: entry.is_some(),
        // Copied plugins render the state as `[disabled]`; live plugins
        // (installed from a local marketplace directory) render it as
        // `(enabled)` / `(disabled)`. Accept both delimiters so a disabled
        // live plugin isn't reported as enabled.
        enabled: entry.is_some_and(|line| {
            let lower = line.to_ascii_lowercase();
            !lower.contains("[disabled]") && !lower.contains("(disabled)")
        }),
        version: entry.and_then(parse_copilot_list_version),
    }
}

/// Pull the version out of a `copilot plugin list` entry line.
///
/// Copilot renders it as a parenthesized `v`-prefixed token, both for copied
/// entries (`• wt-agent-hooks@wt-local (v0.1.0)`) and live ones
/// (`• wt-agent-hooks@wt-local (v0.1.6) (enabled)`). The line also carries
/// `(enabled)` / `[disabled]` state markers, so match on the `v` prefix plus a
/// successful semver parse rather than on "first parenthesized group".
///
/// `None` when the line carries no parseable version — the caller falls back
/// to the CLI's on-disk records.
fn parse_copilot_list_version(line: &str) -> Option<Version> {
    line.split(['(', ')', '[', ']', ' ', '\t'])
        .filter_map(|token| token.strip_prefix('v'))
        .find_map(|token| token.parse::<Version>().ok())
}

/// Search for our marketplace name in the `Registered marketplaces:`
/// section. We only consider lines after the section header so the
/// "Included with GitHub Copilot:" preamble (built-in marketplaces we
/// don't own) doesn't produce false positives.
///
/// Encoding-agnostic: matches on `<MARKETPLACE> ` (with a trailing
/// space) so we don't depend on the rendered bullet character.
fn parse_copilot_marketplace_list(stdout: &str) -> bool {
    let mut in_registered = false;
    for l in stdout.lines() {
        let trimmed = l.trim_end();
        if trimmed.contains("Registered marketplaces") {
            in_registered = true;
            continue;
        }
        if !in_registered {
            continue;
        }
        // Look for `<marketplace> (` or `<marketplace>` at end-of-line,
        // anywhere on the line. Avoids depending on the leading bullet.
        let needle_paren = format!("{} (", MARKETPLACE_NAME);
        if trimmed.contains(&needle_paren) || trimmed.ends_with(MARKETPLACE_NAME) {
            return true;
        }
    }
    false
}

#[derive(Debug, Clone, Copy)]
struct PluginPresence {
    installed: bool,
    enabled: bool,
    /// Version the CLI itself reported, when its listing carries one.
    /// `None` means "this CLI's list output doesn't say" — the caller falls
    /// back to the CLI's on-disk records rather than paying a second spawn
    /// just to learn a version number.
    version: Option<Version>,
}

/// Parse `claude plugin list --json` output. Returns `None` if the JSON
/// doesn't conform — caller falls back to fs heuristics.
///
/// Sample (Claude 2.1.133):
/// `[{"id":"wt-agent-hooks@wt-local","version":"0.1.0","scope":"user",
///    "enabled":true,"installPath":"...","installedAt":"...",...}]`
fn parse_claude_plugin_list_json(stdout: &str) -> Option<PluginPresence> {
    let v: Value = serde_json::from_str(stdout.trim()).ok()?;
    let arr = v.as_array()?;
    let id_target = format!("{}@{}", PLUGIN_NAME, MARKETPLACE_NAME);
    for entry in arr {
        let id = entry.get("id").and_then(|x| x.as_str()).unwrap_or("");
        if id == id_target {
            let enabled = entry
                .get("enabled")
                .and_then(|x| x.as_bool())
                .unwrap_or(true);
            return Some(PluginPresence {
                installed: true,
                enabled,
                version: entry
                    .get("version")
                    .and_then(|x| x.as_str())
                    .and_then(|s| s.parse::<Version>().ok()),
            });
        }
    }
    Some(PluginPresence {
        installed: false,
        enabled: false,
        version: None,
    })
}

/// Parse `claude plugin marketplace list --json`. Looks for any entry
/// with `name == "wt-local"`.
fn parse_claude_marketplace_list_json(stdout: &str) -> Option<bool> {
    let v: Value = serde_json::from_str(stdout.trim()).ok()?;
    let arr = v.as_array()?;
    Some(
        arr.iter()
            .any(|e| e.get("name").and_then(|x| x.as_str()) == Some(MARKETPLACE_NAME)),
    )
}

/// Parse `gemini extensions list -o json`. Looks for our extension by
/// `name`. `enabled` derives from `isActive` (the field gemini surfaces
/// for "is this extension active in the current scope?").
fn parse_gemini_extensions_list_json(stdout: &str) -> Option<PluginPresence> {
    let v: Value = serde_json::from_str(stdout.trim()).ok()?;
    let arr = v.as_array()?;
    for entry in arr {
        let name = entry.get("name").and_then(|x| x.as_str()).unwrap_or("");
        if name == GEMINI_EXTENSION_DIR_NAME {
            let enabled = entry
                .get("isActive")
                .and_then(|x| x.as_bool())
                .unwrap_or(true);
            return Some(PluginPresence {
                installed: true,
                enabled,
                version: entry
                    .get("version")
                    .and_then(|x| x.as_str())
                    .and_then(|s| s.parse::<Version>().ok()),
            });
        }
    }
    Some(PluginPresence {
        installed: false,
        enabled: false,
        version: None,
    })
}

/// Parse `codex plugin marketplace list` plain-text output.
/// Returns `(registered, root_path)` where `registered` is true when a
/// row whose first whitespace-delimited column equals `wt-local`
/// exists, and `root_path` is the remainder of that row trimmed.
fn parse_codex_marketplace_list(stdout: &str) -> (bool, Option<String>) {
    for line in stdout.lines() {
        let line = line.trim();
        // Skip header and blank lines.
        if line.is_empty() || line.starts_with("MARKETPLACE") {
            continue;
        }
        let mut split = line.splitn(2, char::is_whitespace);
        let name = match split.next() {
            Some(s) => s.trim(),
            None => continue,
        };
        if name == MARKETPLACE_NAME {
            let rest = split.next().unwrap_or("").trim();
            let path = if rest.is_empty() {
                None
            } else {
                Some(rest.to_string())
            };
            return (true, path);
        }
    }
    (false, None)
}

/// Parse `codex plugin list` plain-text output. Returns true when a row
/// for `wt-agent-hooks` exists AND its STATUS column starts with
/// "installed" (not "not installed", "available", etc.).
fn parse_codex_plugin_list(stdout: &str) -> bool {
    // Real Codex output lists the plugin as "wt-agent-hooks@wt-local".
    // We accept either the qualified or bare form (forward-compat).
    let qualified = format!("{}@{}", PLUGIN_NAME, MARKETPLACE_NAME);
    for line in stdout.lines() {
        let line = line.trim_end();
        if line.is_empty()
            || line.starts_with("PLUGIN")
            || line.starts_with("Marketplace ")
            || line.starts_with("C:\\")
            || line.starts_with('/')
            || line.starts_with('.')
        {
            continue;
        }
        let mut cols = line.split_whitespace();
        let name = match cols.next() {
            Some(s) => s,
            None => continue,
        };
        let matches = name == PLUGIN_NAME || name == qualified;
        if !matches {
            continue;
        }
        let rest: Vec<&str> = cols.collect();
        if rest.is_empty() {
            return false;
        }
        // Status column starts here. Only an "installed*" status
        // (installed / installed, enabled / installed, disabled)
        // counts as installed — "not installed", "available", and
        // any other status mean the plugin is not active.
        return rest[0].starts_with("installed");
    }
    false
}

/// Parse `codex plugin list` for the reconciliation upgrade flow. Returns
/// `Some(InstalledInfo)` only when the wt-agent-hooks row reports an
/// `installed*` status, extracting the version (column 3), the enabled
/// flag (`installed, enabled` vs `installed, disabled`), and the PATH
/// column (which lives under the marketplace directory Codex is
/// registered against). Returns `None` for "not installed" /
/// "available" / missing rows so the caller treats the plugin as absent.
///
/// Sibling of [`parse_codex_plugin_list`]; that function returns a
/// bool used by the install verifier, this one returns the richer
/// state used by `decide_upgrade`.
fn parse_codex_plugin_list_entry(stdout: &str) -> Option<InstalledInfo> {
    let qualified = format!("{}@{}", PLUGIN_NAME, MARKETPLACE_NAME);
    for line in stdout.lines() {
        let line = line.trim_end();
        if line.is_empty()
            || line.starts_with("PLUGIN")
            || line.starts_with("Marketplace ")
            || line.starts_with("C:\\")
            || line.starts_with('/')
            || line.starts_with('.')
        {
            continue;
        }
        let cols = whitespace_tokens(line);
        let (_, name) = *cols.first()?;
        if name != PLUGIN_NAME && name != qualified {
            continue;
        }
        let rest = &cols[1..];
        // Must start with "installed" (rules out "not installed",
        // "available", etc.).
        if !rest
            .first()
            .map(|(_, s)| s.starts_with("installed"))
            .unwrap_or(false)
        {
            return None;
        }
        // Enabled unless the next status token explicitly says
        // "disabled". Codex doesn't currently expose a disable
        // subcommand, but be defensive in case that changes.
        let enabled = rest
            .get(1)
            .map(|(_, s)| !s.starts_with("disabled"))
            .unwrap_or(true);
        // Version column: first token after the status word(s) that parses
        // as semver, or the "-" Codex prints when it has no version to
        // report. Its offset also anchors the PATH column below.
        let version_at = rest
            .iter()
            .skip(1)
            .position(|(_, t)| t.parse::<Version>().is_ok() || *t == "-")
            .map(|i| i + 1);
        let version = version_at.and_then(|i| rest[i].1.parse::<Version>().ok());
        // PATH column: everything left on the line after the version token,
        // so a directory containing spaces survives (the packaged bundle
        // lives under `C:\Program Files\WindowsApps\...`). Splitting on
        // whitespace and taking one token would truncate exactly the paths
        // real users have.
        let registered_source = version_at
            .map(|i| {
                let (start, token) = rest[i];
                line[start + token.len()..].trim()
            })
            .filter(|path| !path.is_empty() && *path != "-")
            .map(PathBuf::from);
        return Some(InstalledInfo {
            version,
            enabled,
            loads_live: false,
            registered_source,
            gemini_source: None,
            gemini_type: None,
        });
    }
    None
}

/// Whitespace-separated tokens of `line` paired with their byte offsets.
///
/// Column-formatted CLI output has a trailing free-form column (a path)
/// that may itself contain whitespace. Keeping each token's offset lets a
/// parser consume the fixed columns and then take the rest of the line
/// verbatim.
fn whitespace_tokens(line: &str) -> Vec<(usize, &str)> {
    let mut out = Vec::new();
    let mut cursor = 0;
    for token in line.split_whitespace() {
        // `token` is a slice of `line[cursor..]` and they are visited in
        // order, so the search always succeeds; the offset is the point.
        //
        // Give up on the whole line rather than skipping a token if it ever
        // doesn't: a dropped column shifts every reading after it, so the
        // version and PATH would be taken from the wrong places and land as a
        // confident but wrong upgrade decision. An empty list instead makes
        // the caller read the row as absent, which is the conservative answer.
        let Some(relative) = line[cursor..].find(token) else {
            return Vec::new();
        };
        let start = cursor + relative;
        out.push((start, token));
        cursor = start + token.len();
    }
    out
}

// ---------------------------------------------------------------------------
// Public uninstall entry point (Track 2 / #18)
// ---------------------------------------------------------------------------

/// Run uninstall against `scope`. Best-effort: every step is logged but
/// failures never abort the run. CLIs not on PATH are recorded with
/// `attempted: false` and a message; legacy staging directories are
/// still swept in the background so we don't leave behind orphan files
/// from older wta builds.
pub fn uninstall(scope: CliScope) -> UninstallReport {
    let _mutation_guard = match acquire_hook_mutation_mutex() {
        Ok(guard) => guard,
        Err(reason) => {
            return UninstallReport {
                schema_version: UNINSTALL_SCHEMA_VERSION,
                clis: CliKind::ALL
                    .iter()
                    .copied()
                    .filter(|kind| scope.includes(*kind))
                    .map(|kind| CliUninstallResult {
                        name: kind.name(),
                        attempted: false,
                        plugin_uninstalled: Some(false),
                        marketplace_removed: None,
                        staging_dir_removed: false,
                        messages: vec![reason.clone()],
                    })
                    .collect(),
            };
        }
    };
    let home = home_dir();
    UninstallReport {
        schema_version: UNINSTALL_SCHEMA_VERSION,
        clis: CliKind::ALL
            .iter()
            .copied()
            .filter(|k| scope.includes(*k))
            .map(|k| uninstall_for(k, home.as_deref()))
            .collect(),
    }
}

fn uninstall_for(cli: CliKind, home: Option<&Path>) -> CliUninstallResult {
    match cli {
        CliKind::Copilot => copilot_uninstall(home),
        CliKind::Claude => claude_uninstall(home),
        CliKind::Gemini => gemini_uninstall(home),
        CliKind::Codex => uninstall_for_codex(home),
        CliKind::OpenCode => opencode_uninstall(home),
        CliKind::Antigravity => antigravity::uninstall(home),
    }
}

fn copilot_uninstall(home: Option<&Path>) -> CliUninstallResult {
    let mut out = CliUninstallResult {
        name: CliKind::Copilot.name(),
        attempted: false,
        plugin_uninstalled: None,
        marketplace_removed: None,
        staging_dir_removed: false,
        messages: Vec::new(),
    };
    let plugin_ref = format!("{}@{}", PLUGIN_NAME, MARKETPLACE_NAME);

    if which::which("copilot").is_ok() {
        out.attempted = true;
        let cli_removed = spawn_step(
            &mut out.messages,
            "copilot",
            &["plugin", "uninstall", &plugin_ref],
            &["is not installed"],
        );
        let config_clean = cleanup_copilot_plugin_config(home, &mut out.messages);
        out.plugin_uninstalled = Some(cli_removed && config_clean);
        // `--force`: marketplace removal would otherwise refuse if
        // anything is still installed under it (e.g. previous step
        // failed). Belt-and-braces.
        out.marketplace_removed = Some(spawn_step(
            &mut out.messages,
            "copilot",
            &[
                "plugin",
                "marketplace",
                "remove",
                MARKETPLACE_NAME,
                "--force",
            ],
            &["is not registered"],
        ));
    } else {
        out.messages
            .push("copilot CLI not on PATH; skipped CLI steps".into());
    }

    out.staging_dir_removed = sweep_legacy_staging_dirs(&mut out.messages, CliKind::Copilot);
    out
}

fn cleanup_copilot_plugin_config(home: Option<&Path>, messages: &mut Vec<String>) -> bool {
    let Some(home) = home else {
        messages.push("copilot config cleanup skipped: home directory unavailable".into());
        return false;
    };
    let path = home.join(".copilot").join("config.json");
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return true,
        Err(error) => {
            messages.push(format!("failed to read {}: {}", path.display(), error));
            return false;
        }
    };
    let mut config: Value = match serde_json::from_str(&strip_jsonc_line_comments(&text)) {
        Ok(config) => config,
        Err(error) => {
            messages.push(format!("failed to parse {}: {}", path.display(), error));
            return false;
        }
    };
    let Some(entries) = config
        .get_mut("installedPlugins")
        .and_then(Value::as_array_mut)
    else {
        return true;
    };
    let before = entries.len();
    entries.retain(|entry| {
        entry.get("name").and_then(Value::as_str) != Some(PLUGIN_NAME)
            || entry.get("marketplace").and_then(Value::as_str) != Some(MARKETPLACE_NAME)
    });
    if entries.len() == before {
        return true;
    }
    let serialized = match serde_json::to_string_pretty(&config) {
        Ok(serialized) => serialized,
        Err(error) => {
            messages.push(format!("failed to encode {}: {}", path.display(), error));
            return false;
        }
    };
    if let Err(error) = fs::write(&path, serialized) {
        messages.push(format!("failed to write {}: {}", path.display(), error));
        return false;
    }
    messages.push(format!(
        "removed stale {}@{} entry from {}",
        PLUGIN_NAME,
        MARKETPLACE_NAME,
        path.display()
    ));
    true
}

fn claude_uninstall(home: Option<&Path>) -> CliUninstallResult {
    let mut out = CliUninstallResult {
        name: CliKind::Claude.name(),
        attempted: false,
        plugin_uninstalled: None,
        marketplace_removed: None,
        staging_dir_removed: false,
        messages: Vec::new(),
    };
    let plugin_ref = format!("{}@{}", PLUGIN_NAME, MARKETPLACE_NAME);

    if which::which("claude").is_ok() {
        out.attempted = true;
        out.plugin_uninstalled = Some(spawn_step(
            &mut out.messages,
            "claude",
            &["plugin", "uninstall", &plugin_ref],
            &[],
        ));
        out.marketplace_removed = Some(spawn_step(
            &mut out.messages,
            "claude",
            &["plugin", "marketplace", "remove", MARKETPLACE_NAME],
            &[],
        ));
    } else {
        out.messages
            .push("claude CLI not on PATH; skipped CLI steps".into());
    }

    out.staging_dir_removed = sweep_legacy_staging_dirs(&mut out.messages, CliKind::Claude);

    // Belt-and-braces: clean up the legacy hooks block we may have
    // written in pre-plugin-install builds. install_for_claude already
    // does this on every startup, but uninstall should leave nothing
    // behind either way.
    if let Some(home) = home {
        let settings_path = home.join(".claude").join("settings.json");
        if let Err(e) = cleanup_legacy_claude_hooks(&settings_path) {
            out.messages.push(format!(
                "legacy hooks cleanup failed at {}: {}",
                settings_path.display(),
                e,
            ));
        }
    }

    out
}

fn gemini_uninstall(home: Option<&Path>) -> CliUninstallResult {
    let mut out = CliUninstallResult {
        name: CliKind::Gemini.name(),
        attempted: false,
        // Gemini has no marketplace surface.
        plugin_uninstalled: None,
        marketplace_removed: None,
        staging_dir_removed: false,
        messages: Vec::new(),
    };

    let cli_ok = which::which("gemini").is_ok();
    if cli_ok {
        out.attempted = true;
        // Gemini CLI 0.41.2 has two non-fatal exit-1 conditions on
        // `extensions uninstall` that we want reported as `ok`:
        //
        // 1. Libuv shutdown crash. The extension is removed and
        //    `Extension "wt-agent-hooks" successfully uninstalled.`
        //    is printed; then Node aborts with
        //    `Assertion failed: !(handle->flags & UV_HANDLE_CLOSING)`
        //    and exit code `0xC0000409` (-1073740791).
        //
        // 2. Already-uninstalled idempotency. If the extension dir
        //    is already gone (e.g. user ran uninstall twice, or a
        //    previous run only left the on-disk dir behind),
        //    Gemini exits 1 with stderr
        //    `Failed to uninstall "wt-agent-hooks": Extension not found.`
        //    The desired state (extension absent) is achieved either
        //    way.
        //
        // Either substring matching converts the failure to a clean
        // `ok` line so `wta hooks uninstall` and other diagnostics
        // status report don't mislead users.
        out.plugin_uninstalled = Some(spawn_step(
            &mut out.messages,
            "gemini",
            &["extensions", "uninstall", GEMINI_EXTENSION_DIR_NAME],
            &["successfully uninstalled", "extension not found"],
        ));
    } else {
        out.messages
            .push("gemini CLI not on PATH; will remove extension dir directly".into());
    }

    // Whether or not the CLI step succeeded, remove the on-disk dir so
    // we leave no orphan files. Gemini's own uninstall normally does
    // this, so the second sweep is a no-op when the CLI succeeded.
    let mut all_removed = true;
    if let Some(home) = home {
        let ext_dir = gemini_extension_dir(home);
        if ext_dir.exists() {
            match fs::remove_dir_all(&ext_dir) {
                Ok(_) => {
                    out.messages.push(format!("removed {}", ext_dir.display()));
                }
                Err(e) => {
                    all_removed = false;
                    out.messages
                        .push(format!("failed to remove {}: {}", ext_dir.display(), e,));
                }
            }
        }
    }

    // Also sweep #17 / #20-style legacy LOCALAPPDATA staging — Gemini
    // never staged there in the current code path, but older wta builds
    // may have if a user upgraded across architectures.
    let legacy_ok = sweep_legacy_staging_dirs(&mut out.messages, CliKind::Gemini);

    out.staging_dir_removed = all_removed && legacy_ok;
    out
}

fn opencode_uninstall(home: Option<&Path>) -> CliUninstallResult {
    let mut out = CliUninstallResult {
        name: CliKind::OpenCode.name(),
        attempted: false,
        plugin_uninstalled: None,
        marketplace_removed: None,
        staging_dir_removed: true,
        messages: Vec::new(),
    };
    let Some(home) = home else {
        out.messages.push("home path not provided; skipping".into());
        return out;
    };
    let dir = opencode_plugins_dir(home);
    let js = dir.join(OPENCODE_PLUGIN_JS);
    let support_dir = opencode_support_dir(home);
    if !js.exists() && !support_dir.exists() {
        out.messages.push("OpenCode plugin is not installed".into());
        return out;
    }
    let managed_js = fs::read_to_string(&js)
        .map(|text| text.contains(OPENCODE_MANAGED_MARKER))
        .unwrap_or(false)
        || opencode::managed_entry(home);
    let managed_support = opencode::managed_support(home);
    if (js.exists() && !managed_js) || (support_dir.exists() && !managed_support && !managed_js) {
        out.messages.push(format!(
            "refusing to remove non-managed OpenCode hook files under {}",
            dir.display()
        ));
        out.plugin_uninstalled = Some(false);
        return out;
    }

    out.attempted = true;
    let mut removed = true;
    if let Err(error) = opencode::remove_support_files(home) {
        out.messages.push(error.to_string());
        out.plugin_uninstalled = Some(false);
        return out;
    }
    let bridge = support_dir.join(OPENCODE_LEGACY_BRIDGE_PS1);
    if bridge.exists() {
        if let Err(e) = fs::remove_file(&bridge) {
            removed = false;
            out.messages
                .push(format!("failed to remove {}: {}", bridge.display(), e));
        }
    }
    // Keep the JavaScript ownership marker until the support artifacts are
    // gone. If any earlier removal fails, the next uninstall can still
    // identify and repair the managed installation.
    if removed {
        let manifest = support_dir.join(OPENCODE_MANIFEST);
        if manifest.exists() {
            if let Err(e) = fs::remove_file(&manifest) {
                removed = false;
                out.messages
                    .push(format!("failed to remove {}: {}", manifest.display(), e));
            }
        }
    }
    if removed {
        let entry = support_dir.join(OPENCODE_PLUGIN_JS);
        if entry.exists() {
            if let Err(error) = fs::remove_file(&entry) {
                removed = false;
                out.messages
                    .push(format!("failed to remove {}: {error}", entry.display()));
            }
        }
    }
    if removed {
        let support_dir_empty = fs::read_dir(&support_dir)
            .map(|mut entries| entries.next().is_none())
            .unwrap_or(false);
        if support_dir_empty {
            if let Err(e) = fs::remove_dir(&support_dir) {
                removed = false;
                out.messages
                    .push(format!("failed to remove {}: {}", support_dir.display(), e));
            }
        }
    }
    if removed && js.exists() {
        if let Err(e) = fs::remove_file(&js) {
            removed = false;
            out.messages
                .push(format!("failed to remove {}: {}", js.display(), e));
        }
    }
    out.plugin_uninstalled = Some(removed);
    if removed {
        out.messages
            .push("removed Intelligent Terminal OpenCode plugin".into());
    }
    out
}

/// Spawn `<exe>` with `args` and append a one-line summary to
/// `messages`. Returns true on success. Never propagates errors —
/// uninstall is best-effort by design.
///
/// `success_substrings`: lower-cased stdout+stderr snippets that mean
/// "the CLI actually finished its work even if the process exited
/// non-zero". Used for CLIs that print a clear success line and then
/// crash on shutdown — e.g., Gemini CLI 0.41.2 prints
/// `Extension "wt-agent-hooks" successfully uninstalled.` and then
/// the underlying Node/libuv runtime aborts with exit code
/// `0xC0000409` and `Assertion failed: !(handle->flags & UV_HANDLE_CLOSING)`.
/// In that scenario the on-disk extension was already removed and the
/// non-zero exit is purely a Node bug; we record it as `ok` so the
/// human-readable uninstall report doesn't mislead the user.
fn spawn_step(
    messages: &mut Vec<String>,
    exe: &str,
    args: &[&str],
    success_substrings: &[&str],
) -> bool {
    match run_plugin_cli_capture(exe, args) {
        Ok(o) if o.success => {
            messages.push(format!("ok: {} {}", exe, args.join(" ")));
            true
        }
        Ok(o) if matches_idempotency_substring(&o.stdout, &o.stderr, success_substrings) => {
            messages.push(format!(
                "ok ({} printed success despite exit {}): {} {}",
                exe,
                o.status_code
                    .map(|c| c.to_string())
                    .unwrap_or_else(|| "?".into()),
                exe,
                args.join(" "),
            ));
            true
        }
        Ok(o) => {
            let combined = if o.stderr.trim().is_empty() {
                o.stdout.trim().to_string()
            } else {
                o.stderr.trim().to_string()
            };
            messages.push(format!(
                "fail ({}): {} {} :: {}",
                o.status_code
                    .map(|c| c.to_string())
                    .unwrap_or_else(|| "?".into()),
                exe,
                args.join(" "),
                combined,
            ));
            false
        }
        Err(e) => {
            messages.push(format!("error: {} {} :: {}", exe, args.join(" "), e));
            false
        }
    }
}

/// Path to the Gemini extension directory we install / inspect / remove.
fn gemini_extension_dir(home: &Path) -> PathBuf {
    home.join(".gemini")
        .join("extensions")
        .join(GEMINI_EXTENSION_DIR_NAME)
}

/// Per-CLI staging directories swept by `wta hooks uninstall`.
///
/// Most entries are *legacy*: they were written by older wta builds and
/// are never touched by the current install path; the sweep exists
/// purely so users upgrading from those builds end up with a clean
/// disk after `wta hooks uninstall`.
///
///   * `<localappdata>\IntelligentTerminal\<cli>-plugin-src\<marketplace>\`
///     was the staging dir #17 wrote into before invoking
///     `<cli> plugin marketplace add` (Copilot, Claude).
///   * `<localappdata>\IntelligentTerminal\gemini-plugin-src\wt-agent-hooks\`
///     was the equivalent Gemini staging dir added by #17's Gemini
///     plugin-CLI flow.
///   * `<localappdata>\IntelligentTerminal\hook-bundle-fallback\<dir>\`
///     was the embedded-fallback materialization location used in the
///     short-lived first commit of #20 before the embedded fallback
///     was removed entirely.
///
/// One entry is *active*: Claude's MSIX WindowsApps-workaround staging
/// at `<localappdata>\IntelligentTerminal\hook-bundle-staging\claude\`
/// (see [`maybe_stage_bundle_for_claude`]). Current wta builds rewrite
/// it on every startup when running from a packaged install. Uninstall
/// sweeps it so a clean uninstall doesn't leave the materialized copy
/// behind.
fn legacy_staging_dirs(cli: CliKind) -> Vec<PathBuf> {
    // Staging copies are transient cache → the `LocalCache\Local` root.
    let Some(root) = crate::runtime_paths::intelligent_terminal_local_root() else {
        return Vec::new();
    };
    let mut dirs = Vec::new();
    // #17-style per-CLI staging.
    match cli {
        CliKind::Copilot => dirs.push(root.join("copilot-plugin-src").join(MARKETPLACE_NAME)),
        CliKind::Claude => dirs.push(root.join("claude-plugin-src").join(MARKETPLACE_NAME)),
        CliKind::Gemini => dirs.push(
            root.join("gemini-plugin-src")
                .join(GEMINI_EXTENSION_DIR_NAME),
        ),
        CliKind::Codex => dirs.push(root.join("codex-plugin-src").join(MARKETPLACE_NAME)),
        CliKind::OpenCode | CliKind::Antigravity => {}
    }
    // #20-first-commit-style embedded-fallback materialization.
    dirs.push(root.join("hook-bundle-fallback").join(cli.dir_name()));
    // Active WindowsApps-workaround staging (Claude and Codex only —
    // Copilot and Gemini don't trip the `cpSync` EPERM that motivated this).
    if matches!(cli, CliKind::Claude | CliKind::Codex) {
        dirs.push(root.join(STAGING_SUBDIR).join(cli.dir_name()));
        // Pre-#124 staging lived under the `LocalState` root, before staging
        // was reclassified as cache. Codex kept writing there until the root
        // fix, so an install predating it leaves a copy behind that the cache
        // root alone never sweeps.
        if let Some(state_root) = crate::runtime_paths::intelligent_terminal_root() {
            let legacy = state_root.join(STAGING_SUBDIR).join(cli.dir_name());
            if !dirs.iter().any(|d| paths_equivalent(d, &legacy)) {
                dirs.push(legacy);
            }
        }
    }
    dirs
}

/// Sweep every legacy staging directory for `cli`. Returns true when
/// every path is either absent or removed successfully.
fn sweep_legacy_staging_dirs(messages: &mut Vec<String>, cli: CliKind) -> bool {
    let dirs = legacy_staging_dirs(cli);
    if dirs.is_empty() {
        messages.push("could not resolve LOCALAPPDATA; legacy staging dirs untouched".into());
        return false;
    }
    let mut all_clean = true;
    for dir in &dirs {
        if !dir.exists() {
            continue;
        }
        match fs::remove_dir_all(dir) {
            Ok(_) => {
                messages.push(format!("removed legacy staging dir {}", dir.display()));
            }
            Err(e) => {
                all_clean = false;
                messages.push(format!(
                    "failed to remove legacy staging dir {}: {}",
                    dir.display(),
                    e,
                ));
            }
        }
    }
    all_clean
}

// ---------------------------------------------------------------------------
// CLI process spawn helpers
// ---------------------------------------------------------------------------

/// Outcome of spawning a CLI, with stdout/stderr captured for callers
/// that need to parse the output (`wta hooks status`).
#[derive(Debug, Clone)]
struct CliRunOutcome {
    success: bool,
    status_code: Option<i32>,
    stdout: String,
    stderr: String,
}

/// Spawn `<exe>` with the given args, capture stdout/stderr, and trace
/// the result. Never returns Err on non-zero exit — callers inspect
/// `outcome.success` themselves so they can keep parsing partial
/// output (e.g. a `plugin list` that prints rows then warns at the
/// end). Only returns Err when the process couldn't be spawned at all
/// (e.g. CLI not on PATH).
///
/// On Windows, `Command::new("foo")` does **not** consult `PATHEXT`,
/// so `.cmd` / `.bat` shims (which is how every Node-based CLI ships
/// here — `copilot.cmd`, `gemini.cmd`) won't be found by name. We
/// resolve through `which::which` first to get the full path
/// (including the extension) and spawn that.
fn run_plugin_cli_capture(exe: &str, args: &[&str]) -> std::io::Result<CliRunOutcome> {
    run_plugin_cli_capture_with_env(exe, args, &[])
}

/// Spawn `<exe> <args...>` on a background thread and return a handle the
/// caller can join later. Used to run two independent read-only `*_status`
/// queries (`plugin list` + `plugin marketplace list`, or any future
/// equivalents for claude/gemini/codex) concurrently so an N-CLI status
/// scan pays max(query_time) per CLI instead of sum(query_time).
///
/// Returns `None` when `Builder::spawn` reports `Err` — typically when
/// the OS refuses thread creation under handle-table or memory pressure.
/// Callers must pair this with [`join_or_run_plugin_cli`], which falls
/// back to a serial in-process run when the handle is `None`. That keeps
/// the verification flow functional under degraded conditions (it just
/// loses the parallelism speedup).
///
/// `label` is a short descriptive string used for the thread name and
/// the warning log; it does not affect behavior.
///
/// The `'static` lifetimes on `exe` and `args` are required by
/// `thread::Builder::spawn`'s `F: Send + 'static` bound — the closure
/// captures them by move and outlives the calling frame. Static string
/// literals at every call site satisfy this naturally.
fn spawn_plugin_cli_query(
    exe: &'static str,
    label: &'static str,
    args: &'static [&'static str],
) -> Option<std::thread::JoinHandle<std::io::Result<CliRunOutcome>>> {
    match std::thread::Builder::new()
        .name(format!("{exe}-status-{label}"))
        .spawn(move || run_plugin_cli_capture(exe, args))
    {
        Ok(h) => Some(h),
        Err(e) => {
            tracing::warn!(
                target: "agent_hooks",
                err = %e,
                exe = exe,
                query = label,
                "thread spawn failed; will run query serially as fallback",
            );
            None
        }
    }
}

/// Join the handle from [`spawn_plugin_cli_query`] and return the
/// `CliRunOutcome`; if the handle is `None` (spawn failed earlier),
/// fall back to running the query serially on the current thread.
///
/// Error handling:
///
///   * `Ok(Ok(o))` — query ran cleanly, return the outcome.
///   * `Ok(Err(io_err))` — `run_plugin_cli_capture` itself returned an
///     IO error (the spawn or wait failed). It already logged the
///     failure via its own `tracing::warn!` before returning, so we
///     don't re-log; collapse to `None`.
///   * `Err(panic_payload)` — the worker thread panicked. This path
///     has **no** prior log line (panics bypass our `tracing` calls
///     in `run_plugin_cli_capture`), so without an explicit log here
///     a thread panic would silently fall through to the filesystem
///     fallback and we'd never know the parallel-status code regressed.
///     Log it at warn so it surfaces in `wta-install-hooks.<date>.log` next
///     to the surrounding `agent_hooks` events.
///
/// `exe` and `args` are echoed into the log so an operator reading
/// the file can tell which CLI / query thread failed without having
/// to cross-reference the thread name from
/// [`spawn_plugin_cli_query`].
fn join_or_run_plugin_cli(
    handle: Option<std::thread::JoinHandle<std::io::Result<CliRunOutcome>>>,
    exe: &str,
    args: &[&str],
) -> Option<CliRunOutcome> {
    match handle {
        Some(h) => match h.join() {
            Ok(Ok(o)) => Some(o),
            Ok(Err(_)) => {
                // run_plugin_cli_capture already logged the IO error.
                None
            }
            Err(payload) => {
                // The query thread panicked. Extract the panic message
                // if it's a &str / String (the common case from
                // `panic!()` / `assert!()`); otherwise stringify the
                // type id for a generic diagnostic.
                let msg = if let Some(s) = payload.downcast_ref::<&'static str>() {
                    (*s).to_string()
                } else if let Some(s) = payload.downcast_ref::<String>() {
                    s.clone()
                } else {
                    "(non-string panic payload)".to_string()
                };
                tracing::warn!(
                    target: "agent_hooks",
                    exe = exe,
                    args = ?args,
                    panic_msg = %msg,
                    "plugin CLI query thread panicked; status verification will fall back to filesystem heuristics",
                );
                None
            }
        },
        None => run_plugin_cli_capture(exe, args).ok(),
    }
}

/// Same as [`run_plugin_cli_capture`] but injects the supplied
/// `(name, value)` pairs into the spawned child's environment.
/// Used by `install_for_gemini` to set
/// `GEMINI_CLI_TRUST_WORKSPACE=true` so `gemini extensions install`
/// doesn't hang on the headless folder-trust prompt; behaves
/// identically to `run_plugin_cli_capture` when `env` is empty.
fn run_plugin_cli_capture_with_env(
    exe: &str,
    args: &[&str],
    env: &[(&str, &str)],
) -> std::io::Result<CliRunOutcome> {
    run_plugin_cli_capture_in(exe, args, env, None)
}

fn run_plugin_cli_capture_in(
    exe: &str,
    args: &[&str],
    env: &[(&str, &str)],
    cwd: Option<&Path>,
) -> std::io::Result<CliRunOutcome> {
    use std::process::Stdio;
    let resolved = which::which(exe).ok();
    let mut cmd = match &resolved {
        Some(p) => std::process::Command::new(p),
        None => std::process::Command::new(exe),
    };
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (k, v) in env {
        cmd.env(k, v);
    }
    if let Some(cwd) = cwd {
        cmd.current_dir(cwd);
    }

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    let output = cmd.output()?;
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    if !output.status.success() {
        tracing::warn!(
            target: "agent_hooks",
            exe = exe,
            args = ?args,
            stdout = %stdout.trim(),
            stderr = %stderr.trim(),
            status = ?output.status.code(),
            "plugin CLI returned non-zero exit",
        );
    } else {
        tracing::info!(
            target: "agent_hooks",
            exe = exe,
            args = ?args,
            stdout = %stdout.trim(),
            "plugin CLI succeeded",
        );
    }
    Ok(CliRunOutcome {
        success: output.status.success(),
        status_code: output.status.code(),
        stdout,
        stderr,
    })
}

/// Thin Err-on-non-zero wrapper around [`run_plugin_cli_capture`] used
/// by the install path, where any failure normally aborts the remaining
/// steps.
///
/// `idempotency_substrings`: lower-cased stdout+stderr snippets that
/// indicate "the goal state was reached even though the process exited
/// non-zero" — either because the work was already done (idempotency)
/// or because the CLI crashed *after* printing a clear success line
/// (e.g., Gemini CLI 0.41.2's libuv `UV_HANDLE_CLOSING` shutdown
/// crash, exit code `0xC0000409`). When any substring matches, we
/// convert the failure to `Ok(())` and log at info!. Wired per-call-
/// site:
///   * `copilot plugin marketplace add`  -> `["already registered"]`
///   * `gemini extensions install`       -> `["already installed",
///                                            "installed successfully and enabled"]`
///   * everything else (claude marketplace add / install + copilot
///     plugin install) is already exit-0 idempotent on the CLI side.
fn run_plugin_cli(
    exe: &str,
    args: &[&str],
    log_target: &str,
    idempotency_substrings: &[&str],
) -> std::io::Result<()> {
    run_plugin_cli_with_env(exe, args, &[], log_target, idempotency_substrings)
}

/// Same as [`run_plugin_cli`] but injects the supplied `(name, value)`
/// pairs into the spawned child's environment. See
/// [`run_plugin_cli_capture_with_env`] for the underlying mechanics
/// and the `install_for_gemini` use case.
fn run_plugin_cli_with_env(
    exe: &str,
    args: &[&str],
    env: &[(&str, &str)],
    _log_target: &str,
    idempotency_substrings: &[&str],
) -> std::io::Result<()> {
    let outcome = run_plugin_cli_capture_with_env(exe, args, env)?;
    if !outcome.success {
        if matches_idempotency_substring(&outcome.stdout, &outcome.stderr, idempotency_substrings) {
            tracing::info!(
                target: "agent_hooks",
                exe = exe,
                args = ?args,
                "plugin CLI exited non-zero but matched idempotency substring; treating as success",
            );
            return Ok(());
        }
        return Err(std::io::Error::new(
            std::io::ErrorKind::Other,
            format!(
                "{} {} exited {}",
                exe,
                args.join(" "),
                outcome
                    .status_code
                    .map(|c| c.to_string())
                    .unwrap_or_else(|| "?".into()),
            ),
        ));
    }
    Ok(())
}

/// Lower-cased substring search across the captured stdout+stderr for
/// any of `needles`. Returns true on the first hit. Lower-casing both
/// sides keeps the match case-insensitive without per-CLI normalization
/// rules.
fn matches_idempotency_substring(stdout: &str, stderr: &str, needles: &[&str]) -> bool {
    if needles.is_empty() {
        return false;
    }
    let combined = format!("{}\n{}", stdout, stderr).to_ascii_lowercase();
    needles
        .iter()
        .any(|n| combined.contains(&n.to_ascii_lowercase()))
}

/// Return the discovered home directory from `USERPROFILE`/`HOME`.
fn home_dir() -> Option<PathBuf> {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
}

/// Directory name (under `%LOCALAPPDATA%\IntelligentTerminal\`) used to
/// hold per-CLI staging copies of the wt-agent-hooks bundle. We only
/// materialize into it when the resolved source lives under WindowsApps
/// (see [`maybe_stage_bundle_for_claude`]); dev-tree and
/// `WTA_HOOKS_BUNDLE_DIR` runs skip staging and hand the source path
/// directly to the CLI.
const STAGING_SUBDIR: &str = "hook-bundle-staging";

/// True when `path` is under `…\WindowsApps\…` (any segment, any case).
/// Used to detect MSIX-deployed bundle sources that trip Node.js's
/// recursive `fs.cpSync` with `EPERM` (see the long-form rationale at
/// the call site in `install_for_claude`).
fn is_under_windows_apps(path: &Path) -> bool {
    let s = path.to_string_lossy();
    let lower = s.to_ascii_lowercase();
    // Match both forward- and back-slashed forms so the heuristic also
    // works for paths surfaced as `C:/Program Files/WindowsApps/...`
    // (rare but possible if a caller normalises separators).
    lower.contains(r"\windowsapps\") || lower.contains("/windowsapps/")
}

/// If `source` is under WindowsApps, stage a copy into
/// `%LOCALAPPDATA%\IntelligentTerminal\hook-bundle-staging\claude\`
/// and return the staged path. Returns `None` when staging is unnecessary
/// or fails (the caller falls back to `source`).
///
/// Idempotent: removes any stale staging directory first so MSIX upgrades
/// (which bump the version segment in the package path) don't leave
/// orphaned files behind.
fn maybe_stage_bundle_for_claude(source: &Path) -> Option<PathBuf> {
    if !is_under_windows_apps(source) {
        return None;
    }
    // Staging copy is transient cache → the `LocalCache\Local` root.
    let root = crate::runtime_paths::intelligent_terminal_local_root()?;
    let staged = root.join(STAGING_SUBDIR).join(CliKind::Claude.dir_name());
    match restage_bundle_dir(source, &staged) {
        Ok(()) => {
            tracing::info!(
                target: "agent_hooks",
                source = %source.display(),
                staged = %staged.display(),
                "staged claude bundle out of WindowsApps to sidestep Node.js cpSync EPERM",
            );
            Some(staged)
        }
        Err(e) => {
            tracing::warn!(
                target: "agent_hooks",
                err = %e,
                source = %source.display(),
                staged = %staged.display(),
                "failed to stage claude bundle under LOCALAPPDATA; \
                 falling back to WindowsApps source (claude plugin install \
                 may fail with EPERM)",
            );
            None
        }
    }
}

/// Recreate `dst` as a fresh, byte-identical copy of `src`. Removes any
/// preexisting `dst` first.
fn restage_bundle_dir(src: &Path, dst: &Path) -> std::io::Result<()> {
    if dst.exists() {
        fs::remove_dir_all(dst)?;
    }
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent)?;
    }
    copy_dir_recursive(src, dst)
}

/// Minimal recursive directory copy. Sufficient for the wt-agent-hooks
/// bundle, which is a handful of small JSON/PowerShell files and contains
/// no symlinks. Skips `is_symlink` entries defensively rather than trying
/// to recreate them.
fn copy_dir_recursive(src: &Path, dst: &Path) -> std::io::Result<()> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let file_type = entry.file_type()?;
        let src_path = entry.path();
        let dst_path = dst.join(entry.file_name());
        if file_type.is_symlink() {
            // Bundle has no symlinks today; if one ever appears, skip
            // rather than fall back to host-specific symlink behaviour.
            continue;
        }
        if file_type.is_dir() {
            copy_dir_recursive(&src_path, &dst_path)?;
        } else if file_type.is_file() {
            fs::copy(&src_path, &dst_path)?;
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Legacy settings.json cleanup
// ---------------------------------------------------------------------------

/// Strip wta-tagged entries from the top-level `hooks` block of
/// `~/.claude/settings.json`. Pre-plugin-install wta builds wrote our
/// hook entries directly into settings.json; once the plugin is
/// installed via `claude plugin install`, leaving those entries in
/// place would fire each event twice. Idempotent: no-op if there's
/// nothing to clean.
fn cleanup_legacy_claude_hooks(settings_path: &Path) -> std::io::Result<()> {
    let text = match fs::read_to_string(settings_path) {
        Ok(t) if !t.trim().is_empty() => t,
        Ok(_) => return Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };

    let mut settings: Value = match serde_json::from_str(&text) {
        Ok(v) => v,
        Err(e) => {
            tracing::warn!(
                target: "agent_hooks",
                err = %e,
                path = %settings_path.display(),
                "settings.json malformed; leaving untouched",
            );
            return Ok(());
        }
    };

    let Some(root) = settings.as_object_mut() else {
        return Ok(());
    };
    let Some(hooks) = root.get_mut("hooks") else {
        return Ok(());
    };
    let Some(hooks_obj) = hooks.as_object_mut() else {
        return Ok(());
    };

    let mut changed = false;
    let event_names: Vec<String> = hooks_obj.keys().cloned().collect();
    for event_name in event_names {
        let Some(arr) = hooks_obj
            .get_mut(&event_name)
            .and_then(|v| v.as_array_mut())
        else {
            continue;
        };
        let before = arr.len();
        arr.retain(|entry| !entry_is_wta_tagged(entry));
        if arr.len() != before {
            changed = true;
        }
        if arr.is_empty() {
            hooks_obj.remove(&event_name);
        }
    }

    // If the hooks object is now empty, remove it entirely so we don't
    // leave behind a `"hooks": {}` artifact in the user's settings.
    if hooks_obj.is_empty() {
        root.remove("hooks");
        changed = true;
    }

    if !changed {
        return Ok(());
    }

    let serialized = serde_json::to_string_pretty(&settings)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e))?;
    fs::write(settings_path, serialized)?;
    tracing::info!(
        target: "agent_hooks",
        path = %settings_path.display(),
        "stripped legacy wta hooks block",
    );
    Ok(())
}

/// True iff the entry was inserted by us (any nested `command` string
/// references our bridge script or carries the WTA_TAG marker). Used by
/// `cleanup_legacy_claude_hooks` to identify our own entries during
/// migration off the direct-settings.json path.
fn entry_is_wta_tagged(entry: &Value) -> bool {
    let Some(hooks) = entry.get("hooks").and_then(|h| h.as_array()) else {
        return false;
    };
    for h in hooks {
        let Some(cmd) = h.get("command").and_then(|c| c.as_str()) else {
            continue;
        };
        if cmd.contains(WTA_TAG) || cmd.contains("send-event.ps1") {
            return true;
        }
    }
    false
}

// ---------------------------------------------------------------------------
// Copilot stale-marketplace cleanup (issue #21)
// ---------------------------------------------------------------------------

/// Catalog maintenance is deliberately independent of hook opt-out checks.
/// Called under the hook mutation lock, before automatic plugin planning.
/// Only move between shipped release catalogs; custom registrations, Dev/override
/// targets, unresolved bundles and other CLI scopes remain strictly read-only.
fn reconcile_copilot_marketplace(
    scope: CliScope,
    config_dir: &Path,
    expected_source: Option<&Path>,
) -> std::io::Result<()> {
    if !scope.includes(CliKind::Copilot) {
        return Ok(());
    }
    let Some(expected_source) = expected_source else {
        return Ok(());
    };
    if !is_official_copilot_catalog(&expected_source.to_string_lossy()) {
        return Ok(());
    }
    // Do not replace one missing catalog with another. Resolution normally
    // guarantees this; check again in case the package disappeared meanwhile.
    if !expected_source
        .join(".github/plugin/marketplace.json")
        .is_file()
    {
        return Ok(());
    }
    rewrite_copilot_marketplace_path(&config_dir.join("settings.json"), expected_source, true)
}

/// Recognize shipped release catalogs lexically: the old package may be gone.
fn is_official_copilot_catalog(path: &str) -> bool {
    if !Path::new(path).is_absolute() {
        return false;
    }
    let normalized = path.replace('\\', "/").to_ascii_lowercase();
    let parts: Vec<_> = normalized
        .split('/')
        .filter(|part| !part.is_empty())
        .collect();
    if parts.iter().any(|part| matches!(*part, "." | "..")) || parts.len() < 4 {
        return false;
    }
    let tail = &parts[parts.len() - 4..];
    let Some(identity) = tail[1].strip_prefix("microsoft.intelligentterminal_") else {
        return false;
    };
    let identity: Vec<_> = identity.split('_').collect();
    if identity.len() != 4
        || !matches!(identity[1], "x64" | "x86" | "arm64")
        || !identity[2].is_empty()
        || identity[3].len() != 13
        || !identity[3].bytes().all(|byte| byte.is_ascii_alphanumeric())
    {
        return false;
    }
    let version: Vec<_> = identity[0].split('.').collect();
    if version.len() != 4
        || !version.iter().all(|part| {
            !part.is_empty()
                && part.bytes().all(|byte| byte.is_ascii_digit())
                && part.parse::<u16>().is_ok()
        })
    {
        return false;
    }
    tail[0] == "windowsapps" && tail[2] == "wt-agent-hooks" && tail[3] == "copilot"
}

/// Rewrite a stale `extraKnownMarketplaces["wt-local"].source.path` in
/// `~/.copilot/settings.json` so it points at the bundle we resolved on
/// this run. Idempotent and best-effort: no-op when the file is missing,
/// the entry is absent, the path already matches, or the JSON is
/// malformed.
///
/// Why this exists
/// ===============
///
/// `copilot plugin marketplace add wt-local <path>` is silently a no-op
/// when an entry named `wt-local` already exists; it does **not**
/// overwrite the `path` field. So if any earlier wta build (or a
/// since-deleted worktree, or a stale `WTA_HOOKS_BUNDLE_DIR`) registered
/// `wt-local` with a now-wrong path, every subsequent `wta install-hooks`
/// will leave the stale path in place and the new bundle never takes
/// effect. This function detects the mismatch and rewrites the path in
/// place. Copilot's loader uses whatever string lives in `source.path`
/// (per the issue #21 verification), so an in-place rewrite is enough —
/// no need to spawn `copilot plugin uninstall` + `marketplace remove`.
///
/// Scope (issue #21 broadened scope from the verification comment)
/// ----------------------------------------------------------------
///
/// We touch only entries whose `source.source == "directory"` (the local
/// bundle case). GitHub-source entries and non-`wt-local` user-managed
/// marketplaces are left alone unconditionally.
///
/// Concrete `~/.copilot/settings.json` shape we care about:
/// ```jsonc
/// {
///   "extraKnownMarketplaces": {
///     "wt-local": {
///       "source": {
///         "source": "directory",
///         "path": "C:\\old\\stale\\path\\copilot"
///       }
///     }
///   }
/// }
/// ```
fn cleanup_stale_copilot_marketplace(
    settings_path: &Path,
    expected_source: &Path,
) -> std::io::Result<()> {
    // Legacy install/upgrade callers retain strict JSON parsing and the
    // broader custom/development bundle repair.
    rewrite_copilot_marketplace_path(settings_path, expected_source, false)
}

fn rewrite_copilot_marketplace_path(
    settings_path: &Path,
    expected_source: &Path,
    require_official_package: bool,
) -> std::io::Result<()> {
    let text = match fs::read_to_string(settings_path) {
        Ok(t) if !t.trim().is_empty() => t,
        Ok(_) => return Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };

    // Only narrow package maintenance accepts Copilot's leading banner.
    // Legacy install/upgrade parsing must stay strict JSON, as before.
    // Unsupported JSONC inside the body remains untouched in either mode.
    let header_len = if require_official_package {
        text.split_inclusive('\n')
            .take_while(|line| line.trim().is_empty() || line.trim_start().starts_with("//"))
            .map(str::len)
            .sum()
    } else {
        0
    };
    let (header, json) = text.split_at(header_len);
    let mut settings: Value = match serde_json::from_str(json) {
        Ok(v) => v,
        Err(e) => {
            tracing::warn!(
                target: "copilot_hooks",
                err = %e,
                path = %settings_path.display(),
                "settings.json malformed; leaving untouched",
            );
            return Ok(());
        }
    };

    let expected_str = expected_source.to_string_lossy().into_owned();
    let old_path: String;

    {
        let Some(root) = settings.as_object_mut() else {
            return Ok(());
        };
        let Some(extra) = root
            .get_mut("extraKnownMarketplaces")
            .and_then(|v| v.as_object_mut())
        else {
            return Ok(());
        };
        let Some(entry) = extra
            .get_mut(MARKETPLACE_NAME)
            .and_then(|v| v.as_object_mut())
        else {
            return Ok(());
        };
        let Some(source) = entry.get_mut("source").and_then(|v| v.as_object_mut()) else {
            return Ok(());
        };

        // Only rewrite local-directory entries; never touch a user-managed
        // GitHub-sourced wt-local override.
        if source.get("source").and_then(|v| v.as_str()) != Some("directory") {
            return Ok(());
        }

        let current = source
            .get("path")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        if require_official_package && !is_official_copilot_catalog(&current) {
            return Ok(());
        }
        if paths_equivalent(Path::new(&current), expected_source) {
            return Ok(());
        }

        source.insert("path".to_string(), Value::String(expected_str.clone()));
        old_path = current;
    }

    let serialized = serde_json::to_string_pretty(&settings)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e))?;
    fs::write(settings_path, format!("{header}{serialized}"))?;
    tracing::info!(
        target: "copilot_hooks",
        path = %settings_path.display(),
        old = %old_path,
        new = %expected_str,
        "rewrote stale wt-local marketplace path",
    );
    Ok(())
}

/// Compare two filesystem paths for equivalence. Trailing path
/// separators are normalized away, a Windows `\\?\C:` verbatim-disk prefix is
/// folded to its plain `C:` form, and on Windows the comparison is
/// case-insensitive (ASCII-fold; matches typical NTFS semantics for the
/// kinds of paths we deal with — drive letters, ASCII directory names).
/// Other verbatim prefixes (`\\?\UNC\…`) are compared as-is; no CLI we
/// register with has been seen to record one.
/// We avoid `canonicalize` because the stale path may no longer exist
/// on disk, which is precisely the case we want to detect and rewrite.
fn paths_equivalent(a: &Path, b: &Path) -> bool {
    fn normalize(p: &Path) -> Vec<String> {
        p.components()
            .map(|c| {
                // `\\?\C:\x` and `C:\x` name the same directory, and CLIs
                // differ on which form they record: Codex stores the
                // verbatim form in config.toml even though it was handed the
                // plain one. Comparing the raw prefixes would report every
                // such registration as moved and reinstall on every check.
                #[cfg(windows)]
                let s = match c {
                    std::path::Component::Prefix(prefix) => match prefix.kind() {
                        std::path::Prefix::VerbatimDisk(disk) => {
                            format!("{}:", disk as char)
                        }
                        _ => prefix.as_os_str().to_string_lossy().into_owned(),
                    },
                    _ => c.as_os_str().to_string_lossy().into_owned(),
                };
                #[cfg(not(windows))]
                let s = c.as_os_str().to_string_lossy().into_owned();
                if cfg!(windows) {
                    s.to_ascii_lowercase()
                } else {
                    s
                }
            })
            .collect()
    }
    normalize(a) == normalize(b)
}

// ---------------------------------------------------------------------------
// Codex status: CLI-parse path (`codex plugin marketplace list` +
// `codex plugin list`) with a filesystem fallback when the binary
// isn't on PATH. Both helpers default to a safe "not installed"
// response on any IO / parse failure so runtime behavior stays
// conservative.
// ---------------------------------------------------------------------------

fn codex_status(on_path: bool, bin_path: Option<String>, home: Option<&Path>) -> CliStatus {
    let mut out = CliStatus {
        name: CliKind::Codex.name(),
        binary_on_path: on_path,
        binary_path: bin_path,
        marketplace_registered: false,
        marketplace_path: None,
        marketplace_path_valid: false,
        plugin_installed: false,
        plugin_enabled: false,
        installed_version: None,
        bundle_version: None,
        detection_fallback: None,
    };
    if !on_path {
        codex_fs_fallback(&mut out, home);
        populate_marketplace_path(&mut out, CliKind::Codex, home);
        return out;
    }

    // Spawn both read-only queries on threads. `--marketplace wt-local`
    // on the plugin list scopes it to our marketplace only — without
    // that flag Codex dumps every plugin from every registered
    // marketplace (e.g. the ~150-entry `openai-curated` snapshot),
    // which is pure noise. See `copilot_status` for the full parallel
    // rationale.
    let mkt_handle = spawn_plugin_cli_query(
        "codex",
        "marketplace-list",
        &["plugin", "marketplace", "list"],
    );
    let plugin_handle = spawn_plugin_cli_query(
        "codex",
        "plugin-list",
        &["plugin", "list", "--marketplace", MARKETPLACE_NAME],
    );

    let mkt = join_or_run_plugin_cli(mkt_handle, "codex", &["plugin", "marketplace", "list"])
        .filter(|o| o.success)
        .map(|o| parse_codex_marketplace_list(&o.stdout));
    let plugin = join_or_run_plugin_cli(
        plugin_handle,
        "codex",
        &["plugin", "list", "--marketplace", MARKETPLACE_NAME],
    )
    .filter(|o| o.success)
    .map(|o| {
        // Two views of the same stdout: the boolean the install verifier has
        // always used, and the richer row that carries the version column.
        (
            parse_codex_plugin_list(&o.stdout),
            parse_codex_plugin_list_entry(&o.stdout).and_then(|i| i.version),
        )
    });

    match (mkt, plugin) {
        (Some((registered, path)), Some((installed, version))) => {
            out.marketplace_registered = registered;
            if path.is_some() {
                out.marketplace_path = path;
            }
            out.plugin_installed = installed;
            out.plugin_enabled = installed;
            out.installed_version = version.map(|v| v.to_string());
        }
        _ => {
            codex_fs_fallback(&mut out, home);
        }
    }
    populate_marketplace_path(&mut out, CliKind::Codex, home);
    out
}

fn codex_fs_fallback(out: &mut CliStatus, home: Option<&Path>) {
    out.detection_fallback = Some("fs");
    let Some(home) = home else { return };
    let cache_root = home
        .join(".codex")
        .join("plugins")
        .join("cache")
        .join(MARKETPLACE_NAME);

    // Marketplace is "registered" if Codex created the per-marketplace
    // cache dir AND something is inside it. An empty leftover dir from
    // a prior remove should not count.
    out.marketplace_registered = dir_has_entries(&cache_root);

    let plugin_root = codex_plugin_cache_dir(home);
    let installed = dir_has_entries(&plugin_root);
    out.plugin_installed = installed;
    out.plugin_enabled = installed; // Codex has no separate enable flag.
}

fn dir_has_entries(p: &Path) -> bool {
    match fs::read_dir(p) {
        Ok(mut it) => it.next().is_some(),
        Err(_) => false,
    }
}

fn opencode_marketplace_info(home: &Path) -> MarketplaceInfo {
    let status = opencode_status(false, None, Some(home));
    MarketplaceInfo {
        path: status.marketplace_path,
        valid: status.marketplace_path_valid,
    }
}

fn codex_marketplace_info(home: &Path) -> MarketplaceInfo {
    let mut info = MarketplaceInfo {
        path: None,
        valid: false,
    };
    let marketplace_path = home
        .join(".codex")
        .join("plugins")
        .join("cache")
        .join(MARKETPLACE_NAME);
    if marketplace_path.is_dir() {
        info.path = Some(marketplace_path.to_string_lossy().into_owned());
        info.valid = true;
    }
    info
}

fn uninstall_for_codex(home: Option<&Path>) -> CliUninstallResult {
    let mut result = CliUninstallResult {
        name: CliKind::Codex.name(),
        attempted: false,
        plugin_uninstalled: None,
        marketplace_removed: None,
        staging_dir_removed: true,
        messages: Vec::new(),
    };

    let Some(home) = home else {
        result
            .messages
            .push("home path not provided; skipping".into());
        return result;
    };

    let codex_dir = home.join(".codex");
    if !codex_dir.is_dir() {
        result
            .messages
            .push("skipped: no ~/.codex directory".to_string());
        return result;
    }
    result.attempted = true;

    let plugin_ref = format!("{}@{}", PLUGIN_NAME, MARKETPLACE_NAME);
    match run_plugin_cli(
        "codex",
        &["plugin", "remove", &plugin_ref],
        "agent_hooks",
        &["not installed"],
    ) {
        Ok(()) => {
            result.plugin_uninstalled = Some(true);
            result
                .messages
                .push("codex plugin remove succeeded".to_string());
        }
        Err(e) => {
            result.plugin_uninstalled = Some(false);
            result
                .messages
                .push(format!("codex plugin remove failed: {e}"));
        }
    }

    match run_plugin_cli(
        "codex",
        &["plugin", "marketplace", "remove", MARKETPLACE_NAME],
        "agent_hooks",
        &[
            "not registered",
            "not found",
            "not configured",
            "not installed",
        ],
    ) {
        Ok(()) => {
            result.marketplace_removed = Some(true);
            result
                .messages
                .push("codex plugin marketplace remove succeeded".to_string());
        }
        Err(e) => {
            result.marketplace_removed = Some(false);
            result
                .messages
                .push(format!("codex plugin marketplace remove failed: {e}"));
        }
    }

    result.staging_dir_removed = sweep_legacy_staging_dirs(&mut result.messages, CliKind::Codex);

    result
}

// ---------------------------------------------------------------------------
// Per-CLI upgrade flows
// ---------------------------------------------------------------------------
//
// Each CLI exposes a real `update` subcommand:
//   * `copilot plugin update <name>` (verified in GitHub Copilot CLI docs)
//   * `claude plugin update [name]`  (verified in Claude Code CLI docs)
//   * `gemini extensions update <name>` (verified in google-gemini/gemini-cli
//     `packages/cli/src/acp/commands/extensions.ts` `UpdateExtensionCommand`)
//
// Copilot / Claude: re-run the marketplace path cleanup (Copilot already has
// `cleanup_stale_copilot_marketplace`; Claude needs the analogous
// `cleanup_stale_claude_marketplace`), then invoke the CLI's `plugin update`.
//
// Gemini: peek at `~/.gemini/extensions/wt-agent-hooks/.gemini-extension-install.json`
// for the recorded `{type, source}`. If `source` is under the current bundle
// dir AND still a directory, `gemini extensions update` re-pulls from there
// cleanly. Otherwise, (post-MSIX-version-dir-bump symptom — Gemini's
// `checkForExtensionUpdate` silently returns `NOT_UPDATABLE`), fall back to
// uninstall + install. To preserve user intent, we capture `isActive` from
// `gemini extensions list -o json` before uninstall and `extensions disable`
// after reinstall if needed.
//
// Moved registrations
// -------------------
//
// The version comparison above is blind to the failure an Intelligent
// Terminal upgrade actually causes. The package directory is versioned, so a
// new build lands the same hook version at a new path while each CLI's
// `wt-local` registration still names the old one. Copilot loads that
// directory live and silently drops the plugin once it is gone; Claude and
// Codex keep running their cached copy but have no path back to a bundle for
// any later update. So `decide_upgrade` also compares the registered path
// against the directory we expect it to name, and routes a mismatch to the
// same repair a version bump would take (`plugin update` for Copilot/Claude,
// uninstall + reinstall for Codex, which has no `plugin update`).

/// Strict `MAJOR.MINOR.PATCH` parse. We reject anything else (prerelease,
/// build metadata, missing fields) so bundles MUST ship plain semver. If
/// you need a non-`a.b.c` version in the bundle, this code skips the
/// upgrade silently — which is conservative but correct.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Version {
    major: u64,
    minor: u64,
    patch: u64,
}

impl std::str::FromStr for Version {
    type Err = ();
    fn from_str(s: &str) -> Result<Self, ()> {
        let mut parts = s.split('.');
        let major = parts.next().ok_or(())?.parse::<u64>().map_err(|_| ())?;
        let minor = parts.next().ok_or(())?.parse::<u64>().map_err(|_| ())?;
        let patch = parts.next().ok_or(())?.parse::<u64>().map_err(|_| ())?;
        if parts.next().is_some() {
            return Err(());
        }
        Ok(Version {
            major,
            minor,
            patch,
        })
    }
}

impl std::fmt::Display for Version {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

/// Read the `version` field from a JSON file. Returns `None` for any
/// failure mode (missing file, invalid JSON, missing/non-string field,
/// non-semver value). All failures are silent because callers treat
/// `None` as "skip upgrade" — the conservative choice.
fn read_version_field(path: &Path) -> Option<Version> {
    let text = fs::read_to_string(path).ok()?;
    let v: Value = serde_json::from_str(&text).ok()?;
    let s = v.get("version")?.as_str()?;
    s.parse::<Version>().ok()
}

/// Resolve the bundle manifest path for `cli` and read its declared
/// version. Returns `None` when the bundle is unresolvable (e.g. wta is
/// running without an MSIX bundle next to it) or the manifest is missing
/// / malformed.
fn read_bundled_version(cli: CliKind) -> Option<Version> {
    let dir = bundle::resolve_cli_dir(cli)?;
    read_version_field(&bundle_manifest_path(cli, &dir))
}

/// Path of the manifest carrying the bundle version, within a per-CLI bundle
/// directory.
///
/// Doubles as the marker for a complete copy of that directory: it is the
/// deepest file every layout has, so its presence is evidence a recursive
/// copy reached the end rather than the shell of one that failed partway.
fn bundle_manifest_path(cli: CliKind, dir: &Path) -> PathBuf {
    match cli {
        CliKind::Copilot => dir.join("wt-agent-hooks").join("plugin.json"),
        CliKind::Claude => dir
            .join("wt-agent-hooks")
            .join(".claude-plugin")
            .join("plugin.json"),
        CliKind::Codex => dir
            .join("wt-agent-hooks")
            .join(".codex-plugin")
            .join("plugin.json"),
        CliKind::Gemini => dir.join("gemini-extension.json"),
        CliKind::OpenCode => dir.join(OPENCODE_MANIFEST),
        CliKind::Antigravity => dir.join(antigravity::MANIFEST),
    }
}

/// Whether a staging directory holds a usable copy of the bundle.
///
/// `copy_dir_recursive` creates the destination before writing into it and
/// `maybe_stage_bundle_for_*` falls back to the package path when the copy
/// errors, so a half-written staging directory can outlive a failed staging
/// attempt. Treating its mere existence as proof would point
/// [`expected_registration_dir`] at a directory the install never registered
/// against, and read a correct registration as moved on every check.
fn staged_bundle_is_usable(cli: CliKind, staged: &Path) -> bool {
    bundle_manifest_path(cli, staged).is_file()
}

// ---- Installed-state readers ----------------------------------------------

/// What we know about an installed plugin: its version, whether it's
/// enabled, and (for Gemini) the path it was installed from. `version`
/// is `Option` because some CLIs may surface a plugin entry without a
/// parseable version; we treat that as "installed but unknown version"
/// → conservative skip.
#[derive(Debug, Clone)]
struct InstalledInfo {
    version: Option<Version>,
    enabled: bool,
    /// The CLI loads the plugin in place from the registered marketplace
    /// directory instead of keeping its own copy, so the bundle on disk is
    /// already what runs and there is nothing to push an upgrade into.
    /// Copilot-only today; every other CLI copies.
    loads_live: bool,
    /// The directory the CLI's `wt-local` registration names, or a path
    /// underneath it. Carried so the decision can tell "registered against
    /// the bundle we ship" from "registered against some other tree", which
    /// is a repoint, not an upgrade — and which version comparison cannot
    /// see, because both trees usually carry the same hook version.
    ///
    /// Populated for Copilot, Claude, and Codex. `None` means the probe
    /// could not determine the registration, which is treated as "don't
    /// repoint" rather than as evidence of staleness.
    registered_source: Option<PathBuf>,
    /// Gemini-only: the recorded install source path from
    /// `.gemini-extension-install.json`. `None` for Copilot/Claude.
    gemini_source: Option<PathBuf>,
    /// Gemini-only: `type` from the metadata file. We only auto-update
    /// `local` installs; `git`/`link` are user choices we don't
    /// second-guess.
    gemini_type: Option<String>,
}

/// Outcome of reading a CLI's installed-plugin state. `Ok(None)` means "no
/// record found"; `Err` carries a user-facing reason the record was
/// unreadable.
type InstalledProbe = Result<Option<InstalledInfo>, String>;

/// Copilot's installed-plugin state as its own on-disk records describe it.
///
/// A `wt-local` registration that still resolves to a readable plugin
/// directory wins over `config.json`'s `installedPlugins`. Copilot loads a
/// directory marketplace *live* and ignores any copied record for the same
/// plugin: Copilot CLI 1.0.81-9 lists only the live entry even when
/// `installedPlugins` still carries a populated `cache_path` for an older
/// version. Preferring the copied record there would report a version the CLI
/// stopped loading — the same wrong answer as the `v?` this replaced, only
/// harder to notice because it looks like a real number.
fn read_installed_copilot_any(home: &Path) -> InstalledProbe {
    if let Some(live) = read_live_copilot(home) {
        return Ok(Some(live));
    }
    let copied = read_installed_copilot(home)?;
    if copied.is_some() {
        return Ok(copied);
    }
    Ok(read_stale_live_copilot(home))
}

/// A `wt-local` registration that no longer resolves to a readable plugin
/// directory.
///
/// This is what an Intelligent Terminal upgrade leaves behind. The package
/// directory is versioned, so a new build lands beside `wta.exe` at a new
/// path while the registration still names the old one, and the moment the
/// old package is removed Copilot silently drops the plugin: `copilot plugin
/// list` reports "No plugins installed" and exits 0, and no hook fires again.
///
/// The install itself survives — `enabledPlugins` still carries it, and
/// rewriting `source.path` alone brings the plugin straight back with no
/// reinstall. So this has to reach `decide_upgrade` as a live install whose
/// source has moved, not as "nothing installed", which would skip the one
/// repair that runs without the user opening Settings.
///
/// The `enabledPlugins` entry is required: a marketplace registered but never
/// installed from is genuinely not installed, and treating it otherwise would
/// send `upgrade_copilot` after a plugin that was never there.
fn read_stale_live_copilot(home: &Path) -> Option<InstalledInfo> {
    let enabled = copilot_enabled_plugin_entry(home)?;
    let dir = copilot_marketplace_info(home).path?;
    Some(InstalledInfo {
        // Unreadable, and deliberately not guessed: the decision below turns
        // on the source path, not on the version.
        version: None,
        enabled,
        loads_live: true,
        registered_source: Some(PathBuf::from(dir)),
        gemini_source: None,
        gemini_type: None,
    })
}

/// Our `enabledPlugins` entry, or `None` when Copilot has no record of the
/// plugin at all. `Some(false)` means installed but switched off.
fn copilot_enabled_plugin_entry(home: &Path) -> Option<bool> {
    let path = home.join(".copilot").join("settings.json");
    let text = fs::read_to_string(&path).ok()?;
    let v = serde_json::from_str::<Value>(&strip_jsonc_line_comments(&text)).ok()?;
    Some(
        v.get("enabledPlugins")?
            .get(format!("{}@{}", PLUGIN_NAME, MARKETPLACE_NAME))?
            .as_bool()
            .unwrap_or(true),
    )
}

/// Read Copilot's copied-install entry directly from
/// `~/.copilot/config.json`. Pure file IO — no spawn.
fn read_installed_copilot(home: &Path) -> InstalledProbe {
    let path = home.join(".copilot").join("config.json");
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("failed to read {}: {}", path.display(), error)),
    };
    let v: Value = serde_json::from_str(&strip_jsonc_line_comments(&text))
        .map_err(|error| format!("failed to parse {}: {}", path.display(), error))?;
    let Some(entry) = v
        .get("installedPlugins")
        .and_then(Value::as_array)
        .and_then(|entries| {
            entries.iter().find(|entry| {
                entry.get("name").and_then(Value::as_str) == Some(PLUGIN_NAME)
                    && entry.get("marketplace").and_then(Value::as_str) == Some(MARKETPLACE_NAME)
            })
        })
    else {
        return Ok(None);
    };
    let version = entry
        .get("version")
        .and_then(|x| x.as_str())
        .and_then(|s| s.parse::<Version>().ok());
    let enabled = entry
        .get("enabled")
        .and_then(|x| x.as_bool())
        .unwrap_or(true);
    Ok(Some(InstalledInfo {
        version,
        enabled,
        loads_live: false,
        registered_source: None,
        gemini_source: None,
        gemini_type: None,
    }))
}

/// Spawn `claude plugin list --json` and locate our plugin.
///
/// The listing describes the copy under `~/.claude/plugins/cache/`, which
/// says nothing about the marketplace directory that copy came from, so
/// the registration is read separately from `known_marketplaces.json`.
fn read_installed_claude(home: &Path) -> InstalledProbe {
    let outcome = run_plugin_cli_capture("claude", &["plugin", "list", "--json"])
        .map_err(|error| format!("claude plugin list failed to start: {}", error))?;
    if !outcome.success {
        return Err(format!(
            "claude plugin list exited unsuccessfully: {}",
            outcome.stderr.trim()
        ));
    }
    let arr: Value = serde_json::from_str(outcome.stdout.trim())
        .map_err(|error| format!("failed to parse claude plugin list: {}", error))?;
    let entries = arr
        .as_array()
        .ok_or_else(|| "claude plugin list did not return an array".to_string())?;
    let id_target = format!("{}@{}", PLUGIN_NAME, MARKETPLACE_NAME);
    for entry in entries {
        if entry.get("id").and_then(|x| x.as_str()) != Some(id_target.as_str()) {
            continue;
        }
        let version = entry
            .get("version")
            .and_then(|x| x.as_str())
            .and_then(|s| s.parse::<Version>().ok());
        let enabled = entry
            .get("enabled")
            .and_then(|x| x.as_bool())
            .unwrap_or(true);
        return Ok(Some(InstalledInfo {
            version,
            enabled,
            loads_live: false,
            // Recorded path, not a validated one: a registration naming a
            // directory that no longer exists is exactly the state that
            // needs repointing.
            registered_source: claude_marketplace_info(home).path.map(PathBuf::from),
            gemini_source: None,
            gemini_type: None,
        }));
    }
    Ok(None)
}

/// Spawn `codex plugin list` and parse the wt-agent-hooks row to
/// determine installed version + enabled state. Codex is a Rust
/// binary so the list call is fast (~10ms); no PATH probe needed.
/// Returns `None` when the spawn fails, the plugin row is missing,
/// or the status indicates "not installed" / "available".
fn read_installed_codex() -> InstalledProbe {
    // Scope the listing to our marketplace; otherwise Codex prints every
    // plugin from every registered marketplace (~150 lines from the
    // built-in `openai-curated` snapshot) which is wasted work and
    // pollutes the master log.
    let outcome = run_plugin_cli_capture(
        "codex",
        &["plugin", "list", "--marketplace", MARKETPLACE_NAME],
    )
    .map_err(|error| format!("codex plugin list failed to start: {}", error))?;
    if !outcome.success {
        return Err(format!(
            "codex plugin list exited unsuccessfully: {}",
            outcome.stderr.trim()
        ));
    }
    let payload = if !outcome.stdout.trim().is_empty() {
        &outcome.stdout
    } else {
        &outcome.stderr
    };
    Ok(parse_codex_plugin_list_entry(payload))
}

/// Read Gemini's installed extension from disk: version from
/// `gemini-extension.json`, source/type from `.gemini-extension-install.json`.
/// Pure file IO. Treats a missing metadata file as `gemini_source: None`,
/// which forces the upgrade flow into the uninstall+install fallback.
fn read_installed_gemini(home: &Path) -> InstalledProbe {
    let ext_dir = gemini_extension_dir(home);
    let manifest = ext_dir.join("gemini-extension.json");
    let version = read_version_field(&manifest);
    // Treat presence of the manifest file (regardless of parseable version)
    // as "installed". A missing manifest means not installed.
    if !manifest.is_file() {
        return Ok(None);
    }

    // Read enabled/disabled from `gemini extensions list -o json` is the
    // robust source, but it requires a spawn. Skip for the initial probe;
    // the upgrade flow re-reads `isActive` only when it's about to do a
    // destructive fallback (uninstall+install).
    let install_meta = ext_dir.join(".gemini-extension-install.json");
    let (gemini_source, gemini_type) = match fs::read_to_string(&install_meta) {
        Ok(t) => match serde_json::from_str::<Value>(&t) {
            Ok(v) => {
                let src = v.get("source").and_then(|x| x.as_str()).map(PathBuf::from);
                let kind = v.get("type").and_then(|x| x.as_str()).map(String::from);
                (src, kind)
            }
            Err(_) => (None, None),
        },
        Err(_) => (None, None),
    };
    Ok(Some(InstalledInfo {
        version,
        // Disk-read can't distinguish — Gemini stores disabled state in
        // `~/.gemini/settings.json` / scoped settings. For decision
        // purposes, default to `enabled: true` here; the fallback path
        // re-queries via CLI before any destructive action.
        enabled: true,
        loads_live: false,
        registered_source: None,
        gemini_source,
        gemini_type,
    }))
}

fn read_installed_opencode(home: &Path) -> InstalledProbe {
    let dir = opencode_plugins_dir(home);
    let js = dir.join(OPENCODE_PLUGIN_JS);
    let managed_js = match fs::read_to_string(&js) {
        Ok(text) => text.contains(OPENCODE_MANAGED_MARKER),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
        Err(error) => return Err(format!("failed to read {}: {}", js.display(), error)),
    } || opencode::managed_entry(home);
    let support_dir = opencode_support_dir(home);
    let manifest = support_dir.join(OPENCODE_MANIFEST);
    let managed_support = opencode_manifest_is_managed(&manifest);
    if !managed_js && !managed_support {
        return Ok(None);
    }
    let complete = opencode::complete(home);
    Ok(Some(InstalledInfo {
        // A partial managed install must go through OpenCodeCopy even when its
        // surviving manifest already has the current bundle version.
        version: complete.then(|| read_version_field(&manifest)).flatten(),
        enabled: true,
        loads_live: false,
        registered_source: None,
        gemini_source: None,
        gemini_type: None,
    }))
}

// ---- Pure upgrade decision -----------------------------------------------

/// Reason an upgrade is skipped. Surfaced via tracing so packaged-build
/// debugging shows exactly why no action was taken.
#[derive(Debug, Clone, PartialEq, Eq)]
enum SkipReason {
    NotInstalled,
    Disabled,
    /// Installed, but the CLI loads it in place from the bundle directory —
    /// there is no copy to push a newer version into. Distinct from
    /// `NotInstalled`, which is what this used to look like before
    /// `read_live_copilot` recognized the shape, and from `UpToDate`, which
    /// would be a coincidence of the two versions matching rather than a
    /// statement that an upgrade cannot apply.
    LiveInstall,
    UpToDate,
    UnknownInstalledVersion,
    UnknownBundleVersion,
}

/// Action chosen by `decide_upgrade`. Pure data — no side effects yet.
#[derive(Debug, Clone, PartialEq, Eq)]
enum UpgradeAction {
    Skip(SkipReason),
    /// Copilot / Claude: rewrite stale marketplace path, then
    /// `plugin update <name>@<marketplace>`.
    UpdatePlugin,
    /// Codex: no `plugin update` subcommand exists and
    /// `marketplace upgrade` only refreshes Git marketplaces (not the
    /// local `wt-local` marketplace), so we uninstall + reinstall via
    /// the same flow as the first-run installer. Trust hashes in
    /// `~/.codex/config.toml` survive because they hash the hook
    /// *command string* (with the literal `${PLUGIN_ROOT}` token, not
    /// a resolved path), so a reinstall pointing at a different
    /// bundle dir still validates against the cached hash.
    CodexReinstall,
    /// Gemini, source path still under the current bundle:
    /// `gemini extensions update <name>` with trust env.
    GeminiUpdateInPlace,
    /// Gemini, source path stale or non-local: uninstall + install
    /// (and re-disable if the extension was disabled before).
    GeminiReinstall,
    OpenCodeCopy,
}

/// Decide what to do for one CLI given the bundle version and the
/// installed state. Pure function — no IO. All branches covered by
/// `upgrade_decision_*` tests.
///
/// `expected_dir` is the directory a `wt-local` registration should name
/// for this CLI on this machine — the resolved bundle, or the staging copy
/// when the bundle lives under WindowsApps (see
/// [`expected_registration_dir`]). It is consulted to tell a registration
/// that moved from one that is still correct, and by Gemini to decide
/// whether an in-place `extensions update` can work.
fn decide_upgrade(
    cli: CliKind,
    bundle_version: Option<Version>,
    installed: Option<&InstalledInfo>,
    expected_dir: Option<&Path>,
) -> UpgradeAction {
    let Some(bundle_version) = bundle_version else {
        return UpgradeAction::Skip(SkipReason::UnknownBundleVersion);
    };
    let Some(installed) = installed else {
        return UpgradeAction::Skip(SkipReason::NotInstalled);
    };
    if !installed.enabled {
        return UpgradeAction::Skip(SkipReason::Disabled);
    }
    // Whether the CLI's `wt-local` registration still names the directory we
    // expect. `None` when either side is unknown: an unresolvable bundle
    // couldn't be repointed to even if we wanted to, and a probe that can't
    // read the registration has produced no evidence of staleness.
    let registration_moved = match (&installed.registered_source, expected_dir) {
        (Some(src), Some(expected)) => Some(!path_under_dir(src, expected)),
        _ => None,
    };
    // A live install runs whatever is in the directory it is registered
    // against, so there is no copy to push a newer bundle into — but only
    // while that directory is the bundle this wta ships. A registration left
    // pointing at another tree keeps loading *that* tree's hooks, and the
    // repair is the repoint in `upgrade_copilot`, not a version bump. Version
    // comparison can't stand in for this: the two trees usually carry the
    // same hook version, so a stale registration reads as up to date.
    if installed.loads_live {
        return if registration_moved.unwrap_or(false) {
            UpgradeAction::UpdatePlugin
        } else {
            UpgradeAction::Skip(SkipReason::LiveInstall)
        };
    }
    // A copied install keeps running out of its own cache, so a moved
    // registration doesn't break it today — but the marketplace it was
    // installed from is what every later update resolves against, and an
    // Intelligent Terminal upgrade lands the new bundle at a new versioned
    // path. Once the old path is gone the CLI has no way back to a bundle,
    // and the version comparison below can't see any of this because both
    // trees carry the same hook version. Repair it the same way a version
    // bump would be delivered.
    if registration_moved.unwrap_or(false) {
        match cli {
            CliKind::Claude => return UpgradeAction::UpdatePlugin,
            // Codex has no `plugin update`, and `marketplace add` is a no-op
            // against an already-registered name, so the repoint has to go
            // through the uninstall + reinstall in `upgrade_codex`.
            CliKind::Codex => return UpgradeAction::CodexReinstall,
            // Copilot copied installs predate the live-install shape and
            // record no marketplace path; Gemini and OpenCode have no
            // marketplace at all. Nothing to repoint.
            CliKind::Copilot | CliKind::Gemini | CliKind::OpenCode | CliKind::Antigravity => {}
        }
    }
    let Some(installed_version) = installed.version else {
        if cli == CliKind::OpenCode {
            return UpgradeAction::OpenCodeCopy;
        }
        if cli == CliKind::Antigravity {
            return UpgradeAction::UpdatePlugin;
        }
        return UpgradeAction::Skip(SkipReason::UnknownInstalledVersion);
    };
    if installed_version >= bundle_version {
        return UpgradeAction::Skip(SkipReason::UpToDate);
    }
    match cli {
        CliKind::Copilot | CliKind::Claude | CliKind::Antigravity => UpgradeAction::UpdatePlugin,
        CliKind::Codex => UpgradeAction::CodexReinstall,
        CliKind::Gemini => {
            // Auto-update only `local` installs; `git`/`link` are user
            // configurations we don't second-guess.
            let is_local = installed.gemini_type.as_deref() == Some("local");
            let source_under_bundle = match (&installed.gemini_source, expected_dir) {
                (Some(src), Some(bundle_dir)) => src.is_dir() && path_under_dir(src, bundle_dir),
                _ => false,
            };
            if is_local && source_under_bundle {
                UpgradeAction::GeminiUpdateInPlace
            } else {
                UpgradeAction::GeminiReinstall
            }
        }
        CliKind::OpenCode => UpgradeAction::OpenCodeCopy,
    }
}

/// The directory a CLI's `wt-local` registration is expected to name.
///
/// Usually the resolved bundle itself. Claude and Codex re-stage a bundle
/// that lives under WindowsApps before handing it to the CLI
/// (`maybe_stage_bundle_for_claude` / `maybe_stage_bundle_for_codex`), so a
/// packaged install is legitimately registered against the staging copy.
/// Comparing those against the bundle alone would read every packaged
/// registration as moved and reinstall on each upgrade check.
///
/// Staging is best-effort at install time and falls back to the original
/// path, so the bundle itself stays acceptable: callers use
/// [`path_under_dir`], and a registration naming the bundle is rejected only
/// when staging actually produced a usable copy — see
/// [`staged_bundle_is_usable`], which is what keeps a failed staging attempt
/// from making a correct registration look moved.
fn expected_registration_dir(cli: CliKind, bundle_dir: &Path) -> PathBuf {
    if !matches!(cli, CliKind::Claude | CliKind::Codex) || !is_under_windows_apps(bundle_dir) {
        return bundle_dir.to_path_buf();
    }
    match crate::runtime_paths::intelligent_terminal_local_root() {
        Some(root) => {
            let staged = root.join(STAGING_SUBDIR).join(cli.dir_name());
            if staged_bundle_is_usable(cli, &staged) {
                staged
            } else {
                bundle_dir.to_path_buf()
            }
        }
        None => bundle_dir.to_path_buf(),
    }
}

/// True when `path` resolves under (or equals) `dir`.
///
/// Used to test a recorded install source or plugin location against the
/// directory it is expected to live in: Gemini records the extension source
/// it installed from, and Codex reports the plugin directory rather than the
/// marketplace root. Uses `paths_equivalent` semantics (case-insensitive on
/// Windows, no canonicalize) because the recorded path may no longer exist,
/// which is precisely the case worth detecting.
fn path_under_dir(path: &Path, dir: &Path) -> bool {
    // Walk `path`'s ancestors and check for path equivalence.
    let mut cur = Some(path);
    while let Some(c) = cur {
        if paths_equivalent(c, dir) {
            return true;
        }
        cur = c.parent();
    }
    false
}

// ---- Claude marketplace cleanup ------------------------------------------

/// Mirror of `cleanup_stale_copilot_marketplace` for Claude. Rewrites
/// the `wt-local` entry in `~/.claude/plugins/known_marketplaces.json`
/// when its registered `source.path` (and the parallel `installLocation`,
/// if present) no longer points at the current bundle. Idempotent: when
/// the file or entry is missing, or the path already matches, no-op.
///
/// Returns `Ok(())` on success or no-op. Logs warnings on JSON / IO
/// failures and continues without erroring so the caller can proceed
/// with the `plugin update` anyway.
fn cleanup_stale_claude_marketplace(
    known_path: &Path,
    expected_source: &Path,
) -> std::io::Result<()> {
    let text = match fs::read_to_string(known_path) {
        Ok(t) if !t.trim().is_empty() => t,
        Ok(_) => return Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };

    let mut settings: Value = match serde_json::from_str(&text) {
        Ok(v) => v,
        Err(e) => {
            tracing::warn!(
                target: "agent_hooks",
                err = %e,
                path = %known_path.display(),
                "known_marketplaces.json malformed; leaving untouched",
            );
            return Ok(());
        }
    };

    let expected_str = expected_source.to_string_lossy().into_owned();
    let mut changed = false;
    let mut old_path = String::new();

    {
        let Some(root) = settings.as_object_mut() else {
            return Ok(());
        };
        let Some(entry) = root
            .get_mut(MARKETPLACE_NAME)
            .and_then(|v| v.as_object_mut())
        else {
            return Ok(());
        };
        if let Some(source) = entry.get_mut("source").and_then(|v| v.as_object_mut()) {
            if source.get("source").and_then(|v| v.as_str()) == Some("directory") {
                let current = source
                    .get("path")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                if !paths_equivalent(Path::new(&current), expected_source) {
                    source.insert("path".to_string(), Value::String(expected_str.clone()));
                    old_path = current;
                    changed = true;
                }
            }
        }
        // `installLocation` is recorded as a sibling string field at the
        // entry level (per the test fixture in this file). Keep it in
        // lockstep with `source.path` for forward compatibility — Claude
        // re-reads this during plugin resolution and an inconsistent pair
        // could trip path-validation logic in future versions.
        if let Some(install_loc) = entry.get("installLocation").and_then(|v| v.as_str()) {
            if !paths_equivalent(Path::new(install_loc), expected_source) {
                entry.insert(
                    "installLocation".to_string(),
                    Value::String(expected_str.clone()),
                );
                changed = true;
            }
        }
    }

    if !changed {
        return Ok(());
    }

    let serialized = serde_json::to_string_pretty(&settings)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e))?;
    fs::write(known_path, serialized)?;
    tracing::info!(
        target: "agent_hooks",
        path = %known_path.display(),
        old = %old_path,
        new = %expected_str,
        "rewrote stale wt-local marketplace path (claude)",
    );
    Ok(())
}

/// Read the version of the hook plugin a CLI currently has installed.
///
/// Returns `None` when nothing is installed, the CLI name is unknown, or the
/// version can't be determined; callers treat that as "unknown", never as an
/// error.
///
/// Used by `wta hooks install` to report the version it actually verified.
/// Reading it back from the CLI rather than printing the bundle version is
/// deliberate: the bundle version is what we *tried* to install, and asserting
/// that without checking is the same class of claim that made a failed install
/// look successful.
pub fn installed_plugin_version(cli_name: &str) -> Option<String> {
    let home = home_dir()?;
    let cli = CliKind::ALL.iter().find(|k| k.name() == cli_name)?;
    probe_installed(*cli, &home)
        .ok()
        .flatten()
        .and_then(|info| info.version)
        .map(|v| v.to_string())
}

/// Per-CLI dispatch for reading installed-plugin state.
fn probe_installed(cli: CliKind, home: &Path) -> InstalledProbe {
    match cli {
        CliKind::Copilot => read_installed_copilot_any(home),
        CliKind::Claude => {
            // `claude plugin list --json` requires the CLI on PATH; if
            // it isn't, treat as "not installed" rather than spawning.
            if which::which("claude").is_err() {
                Ok(None)
            } else {
                read_installed_claude(home)
            }
        }
        CliKind::Codex => {
            // Codex is a Rust binary so the list call is fast; no
            // need for the PATH presence pre-check we use for Claude.
            read_installed_codex()
        }
        CliKind::Gemini => read_installed_gemini(home),
        CliKind::OpenCode => read_installed_opencode(home),
        CliKind::Antigravity => antigravity::installed(home),
    }
}

/// Per-CLI upgrade entry: read installed state, decide, dispatch.
///
/// `Err` carries a user-facing reason so reconciliation can name what went
/// wrong per CLI; the individual upgrade helpers also log command details.
fn upgrade_one_cli(
    cli: CliKind,
    home: &Path,
    bundle_version: Option<Version>,
) -> Result<(), String> {
    let probe = probe_installed(cli, home);
    let installed = match probe {
        Ok(installed) => installed,
        Err(error) => {
            tracing::warn!(
                target: "agent_hooks",
                cli = cli.name(),
                err = %error,
                "failed to detect installed hook version; reconciliation will retry later",
            );
            return Err(format!(
                "failed to detect the installed hook version: {error}"
            ));
        }
    };

    let expected_dir = expected_registration_dir_for(cli);
    let action = decide_upgrade(
        cli,
        bundle_version,
        installed.as_ref(),
        expected_dir.as_deref(),
    );

    tracing::info!(
        target: "agent_hooks",
        cli = cli.name(),
        installed_version = ?installed.as_ref().and_then(|i| i.version),
        bundle_version = ?bundle_version,
        registered_source = ?installed.as_ref().and_then(|i| i.registered_source.as_deref()),
        expected_dir = ?expected_dir.as_deref(),
        action = ?action,
        "upgrade decision",
    );

    let succeeded = match action {
        UpgradeAction::Skip(_) => true,
        UpgradeAction::UpdatePlugin => match cli {
            CliKind::Copilot => upgrade_copilot(home),
            CliKind::Claude => upgrade_claude(home),
            CliKind::Antigravity => antigravity::install(home).installed(),
            CliKind::Codex => {
                // Defensive: `decide_upgrade` for Codex always returns
                // `CodexReinstall` (Codex has no `plugin update`
                // subcommand), so this arm shouldn't fire. Log and
                // no-op so a future regression is visible without
                // panicking on the blocking-pool thread.
                tracing::error!(
                    target: "agent_hooks",
                    cli = cli.name(),
                    "decide_upgrade returned UpdatePlugin for Codex; skipping (treat as bug)",
                );
                false
            }
            CliKind::Gemini => {
                // Defensive: `decide_upgrade` is the only producer of
                // `UpdatePlugin` and currently only returns it for
                // Copilot/Claude — Gemini always routes to
                // `GeminiUpdateInPlace` / `GeminiReinstall`. If a future
                // refactor breaks that invariant we'd rather skip than
                // panic on the blocking-pool thread (which would only be
                // visible as a silent task failure to whoever cares to
                // look). Log loudly so the inconsistency surfaces.
                tracing::error!(
                    target: "agent_hooks",
                    cli = cli.name(),
                    "decide_upgrade returned UpdatePlugin for Gemini; skipping (treat as bug)",
                );
                false
            }
            CliKind::OpenCode => {
                tracing::error!(
                    target: "agent_hooks",
                    cli = cli.name(),
                    "decide_upgrade returned UpdatePlugin for OpenCode; skipping (treat as bug)",
                );
                false
            }
        },
        UpgradeAction::CodexReinstall => upgrade_codex(home),
        UpgradeAction::GeminiUpdateInPlace => upgrade_gemini_in_place(),
        UpgradeAction::GeminiReinstall => upgrade_gemini_reinstall(home),
        UpgradeAction::OpenCodeCopy => install_for_opencode(home).installed(),
    };
    if succeeded {
        Ok(())
    } else {
        // The helper that failed has already logged the concrete command and
        // stderr; threading that string back through five `bool`-returning
        // upgrade paths would be a bigger change than the report is worth.
        Err(format!(
            "{} hook upgrade failed; see {}",
            cli.name(),
            crate::logging::log_dir()
                .join("wta-install-hooks*.log")
                .display()
        ))
    }
}

fn upgrade_copilot(home: &Path) -> bool {
    let Some(bundle_dir) = bundle::resolve_cli_dir(CliKind::Copilot) else {
        tracing::warn!(target: "copilot_hooks", "bundle unresolvable; cannot upgrade");
        return false;
    };
    let settings_path = home.join(".copilot").join("settings.json");
    if let Err(e) = cleanup_stale_copilot_marketplace(&settings_path, &bundle_dir) {
        tracing::warn!(
            target: "copilot_hooks",
            err = %e,
            "cleanup_stale_copilot_marketplace failed; continuing",
        );
    }
    let plugin_ref = format!("{}@{}", PLUGIN_NAME, MARKETPLACE_NAME);
    match run_plugin_cli(
        "copilot",
        &["plugin", "update", &plugin_ref],
        "copilot_hooks",
        &[],
    ) {
        Ok(()) => true,
        Err(e) => {
            tracing::warn!(
                target: "copilot_hooks",
                err = %e,
                plugin = %plugin_ref,
                "copilot plugin update failed",
            );
            false
        }
    }
}

fn upgrade_claude(home: &Path) -> bool {
    let Some(bundle_dir) = bundle::resolve_cli_dir(CliKind::Claude) else {
        tracing::warn!(target: "agent_hooks", "claude bundle unresolvable; cannot upgrade");
        return false;
    };
    // Re-stage if bundle lives under WindowsApps; the staged path is
    // what we'll rewrite into known_marketplaces.json below.
    let staged = maybe_stage_bundle_for_claude(&bundle_dir);
    let expected_source = staged.as_deref().unwrap_or(&bundle_dir);

    let known_path = home
        .join(".claude")
        .join("plugins")
        .join("known_marketplaces.json");
    if let Err(e) = cleanup_stale_claude_marketplace(&known_path, expected_source) {
        tracing::warn!(
            target: "agent_hooks",
            err = %e,
            "cleanup_stale_claude_marketplace failed; continuing",
        );
    }

    let plugin_ref = format!("{}@{}", PLUGIN_NAME, MARKETPLACE_NAME);
    match run_plugin_cli(
        "claude",
        &["plugin", "update", &plugin_ref],
        "agent_hooks",
        &[],
    ) {
        Ok(()) => true,
        Err(e) => {
            tracing::warn!(
                target: "agent_hooks",
                err = %e,
                plugin = %plugin_ref,
                "claude plugin update failed",
            );
            false
        }
    }
}

/// Codex reconciliation upgrade: reinstall the plugin in place. Codex has no
/// `plugin update` subcommand and `marketplace upgrade` only refreshes
/// Git marketplaces (not the local `wt-local` marketplace), so we
/// re-run the same uninstall + install flow used at first-run.
///
/// Trust hashes recorded in `~/.codex/config.toml` normally survive the
/// reinstall while hook commands stay unchanged. Bundle 0.1.5 intentionally
/// changed them from PowerShell to `wtcli agent-hook`, so existing users must
/// approve the new native commands once through `/hooks`.
fn upgrade_codex(home: &Path) -> bool {
    // 1. Uninstall — `uninstall_for_codex` already tolerates
    //    "not installed" / "not registered" idempotency, so it's safe
    //    to call against a partial install state.
    let result = uninstall_for_codex(Some(home));
    for msg in &result.messages {
        tracing::debug!(
            target: "agent_hooks",
            cli = "codex",
            msg = %msg,
            "codex pre-upgrade uninstall step",
        );
    }
    if !result.succeeded() {
        return false;
    }

    // 2. Reinstall pointing at the current bundle dir. Reuse the
    //    existing install flow so we pick up the WindowsApps staging
    //    and `already registered` tolerance handling.
    install_for_codex(home).installed()
}

fn upgrade_gemini_in_place() -> bool {
    // `extensions update` upstream yargs does NOT accept `--consent` /
    // `--skip-settings` (those are install-only flags). Keep
    // GEMINI_CLI_TRUST_WORKSPACE which is honored as a generic
    // headless-mode signal.
    match run_plugin_cli_with_env(
        "gemini",
        &["extensions", "update", GEMINI_EXTENSION_DIR_NAME],
        &[("GEMINI_CLI_TRUST_WORKSPACE", "true")],
        "gemini_hooks",
        &[],
    ) {
        Ok(()) => true,
        Err(e) => {
            tracing::warn!(
                target: "gemini_hooks",
                err = %e,
                "gemini extensions update failed; reconciliation will retry on the next trigger",
            );
            false
        }
    }
}

/// Gemini reinstall path used when the recorded install source is
/// stale (typical after an MSIX version-dir bump). Captures the
/// `isActive` state via `gemini extensions list -o json` before
/// uninstall so we can restore the disabled flag after reinstall.
fn upgrade_gemini_reinstall(home: &Path) -> bool {
    // 1. Capture enabled/disabled state. If the list spawn fails, assume
    //    enabled (the post-install default); we'd rather re-enable
    //    something the user disabled than leave them with a broken
    //    extension across an MSIX upgrade.
    let was_enabled = match run_plugin_cli_capture("gemini", &["extensions", "list", "-o", "json"])
    {
        Ok(o) if o.success => {
            let payload = if !o.stdout.trim().is_empty() {
                &o.stdout
            } else {
                &o.stderr
            };
            parse_gemini_extensions_list_json(payload)
                .map(|p| p.enabled)
                .unwrap_or(true)
        }
        _ => true,
    };

    // 2. Uninstall — tolerate "extension not found" idempotency.
    let uninstall_succeeded = match run_plugin_cli(
        "gemini",
        &["extensions", "uninstall", GEMINI_EXTENSION_DIR_NAME],
        "gemini_hooks",
        &["extension not found", "successfully uninstalled"],
    ) {
        Ok(()) => true,
        Err(e) => {
            tracing::warn!(
                target: "gemini_hooks",
                err = %e,
                "gemini extensions uninstall (pre-reinstall) failed; trying install anyway",
            );
            false
        }
    };

    // 3. Reinstall pointing at the current bundle dir. Reuse the
    //    existing install flow so we pick up the same staging /
    //    consent / libuv-crash tolerances.
    let install_succeeded = install_for_gemini(home).installed();

    // 4. Restore disabled state if needed.
    let state_restored = if !was_enabled {
        match run_plugin_cli(
            "gemini",
            &["extensions", "disable", GEMINI_EXTENSION_DIR_NAME],
            "gemini_hooks",
            &[],
        ) {
            Ok(()) => true,
            Err(e) => {
                tracing::warn!(
                    target: "gemini_hooks",
                    err = %e,
                    "gemini extensions disable (restore user state) failed",
                );
                false
            }
        }
    } else {
        true
    };

    uninstall_succeeded && install_succeeded && state_restored
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
#[path = "agent_hooks_installer_tests.rs"]
mod tests;
