// tools/wta/src/master/mod.rs
//
// `wta-master` mode — the singleton ACP multiplexer half of the
// helper+master architecture (see doc/specs/Multi-window-agent-pane.md).
//
// Responsibilities:
//   1. Spawn the agent CLI subprocess (claude / copilot / gemini)
//      and wrap its stdio in a `ConnectionTo<Agent>` (master is the
//      *client* of the agent CLI — same role that legacy wta plays
//      today). Built via the `conn.rs` shim (`ClientLink` /
//      `spawn_client`) so call sites keep the old `conn.method().await`
//      shape.
//   2. Listen on a named pipe (path supplied by the C++ side via
//      `--master <pipe-name>`). Accept one wta-helper per connect.
//   3. For each helper, run a `ConnectionTo<Client>` in which master
//      plays the *agent* role (via the shim: `AgentLink` /
//      `spawn_agent`). Forward helper requests to the agent CLI; route
//      inbound `session_notification`s from the agent CLI back to the
//      helper that owns the session.
//
// Forwarding paths:
//   * `helper → master → agent CLI`: every helper request runs
//     through `HelperHandler`'s dispatch (inherent fns on the
//     agent-side builder), a thin pass-through to the agent CLI's
//     `ClientLink`.
//   * `agent CLI → master → helper` (notifications): inbound
//     `session_notification`s land in `MasterClient::session_notification`
//     and are fanned out to the owning helper's notification channel
//     via the `session_to_helper` map (populated in `new_session` /
//     `load_session`).
//   * `agent CLI → master → helper` (requests — request_permission,
//     terminal/*, fs/*): same map carries each helper's `AgentLink`.
//     `MasterClient` looks up the helper by `args.session_id` and calls
//     the matching `AgentLink` method, which re-issues each call as an
//     RPC request over the helper's pipe. The helper-side `WtaClient`
//     then runs the same code path it ran pre-helper-split (TUI
//     permission UI, `ShellManager`, etc.).

use std::collections::{BTreeSet, HashMap, HashSet};
use std::future::Future;
use std::sync::{Arc, OnceLock, Weak};

/// Per-helper notification channel capacity. Sized for bursty chunk
/// streaming during a single agent turn; well above what a healthy
/// helper pipe needs to drain. If it fills up, the helper's pipe is
/// genuinely stuck and we'd rather drop chunks (with a warning) than
/// back-pressure the agent CLI's I/O loop and freeze every other
/// helper sharing this master.
const NOTIF_CHANNEL_CAPACITY: usize = 1024;
const AGENT_INITIALIZE_TIMEOUT_SECS: u64 = 60;
const SESSION_NEW_TIMEOUT_SECS: u64 = 120;
const SESSION_LOAD_TIMEOUT_SECS: u64 = 55;
const SESSION_ROLLBACK_CLOSE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);
const HISTORY_REFRESH_INTERVAL: std::time::Duration = std::time::Duration::from_secs(5);
const HISTORY_PROCESS_IDLE_TTL: std::time::Duration = std::time::Duration::from_secs(30);
const CHAT_AGENT_IDLE_TTL: std::time::Duration = std::time::Duration::from_secs(60);

use agent_client_protocol as acp;
use anyhow::{anyhow, Context, Result};
use tokio::net::windows::named_pipe::{NamedPipeServer, ServerOptions};
use tokio::sync::{mpsc, watch, Mutex, OnceCell};
use tokio::task::LocalSet;
use tokio_util::compat::{TokioAsyncReadCompatExt, TokioAsyncWriteCompatExt};

use crate::agent_lifecycle::providers::CommandIntent;
use crate::protocol::acp::authentication::{
    authentication_result_for_helper, browser_notification, take_auth_attempt_id, AUTH_TIMEOUT,
};
use crate::protocol::acp::conn;
use crate::protocol::acp::spawn::{
    spawn_agent_process_for_source_with_provider, AgentStderrLog, ChildEnvironmentPolicy,
    SharedProviderSelection,
};
use crate::telemetry::ColdStartFailureKind;

pub(crate) mod config;
mod history;
mod session_mcp;
mod shutdown;

use config::MasterConfig;

/// Opaque identifier for a helper connection. Used in logs only;
/// routing keys off `acp::schema::v1::SessionId`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct HelperId(u64);

type AgentCmdKey = String;
type AgentInstanceId = uuid::Uuid;
type AgentCell = Arc<OnceCell<Arc<AgentCli>>>;
type WeakAgentCell = Weak<OnceCell<Arc<AgentCli>>>;

struct CustomModelGeneration {
    config: crate::custom_model_provider::Config,
    generation: u64,
}

#[derive(Clone)]
enum ProviderBinding {
    LegacyEnvironment,
    Native,
    Custom {
        selection_id: String,
        generation: u64,
        config: crate::custom_model_provider::Config,
    },
}

impl ProviderBinding {
    fn admission_binding_key(&self) -> String {
        let inherited;
        let (selection, config) = match self {
            Self::Native => return "native".to_string(),
            Self::LegacyEnvironment => {
                inherited = crate::custom_model_provider::Config::shared_from_env();
                ("legacy", &inherited)
            }
            Self::Custom {
                selection_id,
                config,
                ..
            } => (selection_id.as_str(), config),
        };
        crate::agent_lifecycle::provider_binding_key(selection, config)
    }

    fn pool_key(&self) -> String {
        match self {
            Self::LegacyEnvironment => "legacy".to_string(),
            Self::Native => "native".to_string(),
            Self::Custom {
                selection_id,
                generation,
                ..
            } => format!("{selection_id}@{generation}"),
        }
    }

    fn spawn_selection(&self) -> SharedProviderSelection<'_> {
        match self {
            Self::LegacyEnvironment => SharedProviderSelection::Inherit,
            Self::Native => SharedProviderSelection::Disabled,
            Self::Custom { config, .. } => SharedProviderSelection::Custom(config),
        }
    }

    fn is_model_scoped(&self) -> bool {
        matches!(self, Self::Custom { .. })
    }

    fn has_active_custom_provider(&self) -> bool {
        match self {
            Self::LegacyEnvironment => crate::custom_model_provider::shared_provider_is_complete(),
            Self::Native => false,
            Self::Custom { .. } => true,
        }
    }

    fn telemetry_model_source(
        &self,
        agent_id: &str,
        source: &crate::agent_source::AgentSource,
    ) -> &'static str {
        if matches!(source, crate::agent_source::AgentSource::Host)
            && crate::agent_registry::lookup_profile_by_id(agent_id).byok_mode
                != crate::agent_registry::ByokMode::Unsupported
            && self.has_active_custom_provider()
        {
            "byok"
        } else {
            "provider"
        }
    }
}

#[derive(Clone)]
enum RetirementOperationState {
    InFlight,
    Completed {
        event: serde_json::Value,
        completed_at: tokio::time::Instant,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TabRetirementPhase {
    Fencing,
    CompletedAwaitingDisconnect,
}

struct TabRetirementFence {
    phase: TabRetirementPhase,
    active_operations: usize,
    /// Helpers connected before the fence was established belong to the
    /// outgoing generation. A helper connected after Terminal observes
    /// completion is a replacement and may claim the tab.
    outgoing_helpers: HashSet<HelperId>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct TabRetirementTarget {
    helper_id: HelperId,
    requires_future_disconnect: bool,
}

#[derive(Default)]
struct AllRetirementFence {
    active_operations: usize,
    outgoing_helpers: HashSet<HelperId>,
}

#[derive(Debug)]
enum OwnerlessRetirementSafety {
    Targets(HashSet<String>),
    DenyNextOwner,
}

impl OwnerlessRetirementSafety {
    fn record(&mut self, tab_id: &str) {
        let Self::Targets(targets) = self else {
            return;
        };
        if targets.contains(tab_id) {
            return;
        }
        if targets.len() == OWNERLESS_RETIREMENT_TARGET_CAP {
            *self = Self::DenyNextOwner;
        } else {
            targets.insert(tab_id.to_string());
        }
    }

    fn rejects(&self, tab_id: &str) -> bool {
        match self {
            Self::Targets(targets) => targets.contains(tab_id),
            Self::DenyNextOwner => true,
        }
    }

    fn rekey(&mut self, old_tab_id: &str, new_tab_id: &str) {
        if let Self::Targets(targets) = self {
            if targets.remove(old_tab_id) {
                targets.insert(new_tab_id.to_string());
            }
        }
    }
}

/// Per-session routing entry. Owned by `session_to_helper` and
/// keyed by `acp::schema::v1::SessionId`.
///
/// Two reverse paths share this entry:
///   * `notif_tx`: master's `Client::session_notification` posts here;
///     the helper's `serve_helper` loop drains it and writes back
///     across the pipe.
///   * `forwarder`: master's `Client::request_permission` / `create_terminal`
///     / `terminal_*` / `read_text_file` / `write_text_file` calls
///     directly on this connection. `AgentSideConnection` itself
///     implements `acp::Client` and re-issues each call as an RPC
///     request to the helper.
///
/// `forwarder` is `Option<_>` for one reason only: unit tests below
/// construct routing entries without a real connection. The
/// production path (`new_session` / `load_session`) always sets it
/// to `Some(_)`, and `MasterClient` treats `None` as a routing bug.
#[derive(Clone)]
struct HelperRoute {
    helper_id: HelperId,
    agent_instance_id: AgentInstanceId,
    notif_tx: mpsc::Sender<acp::schema::v1::SessionNotification>,
    forwarder: Option<conn::AgentLink>,
    /// Per-route counter for back-pressure log rate-limiting.
    ///
    /// Chunk-streaming during a single agent turn is high-rate, so if
    /// a helper's pipe stalls and we drop notifications, naively
    /// `warn!`-ing on every drop would flood the log (and add I/O
    /// load right when the system is already strained). Instead the
    /// `session_notification` handler:
    ///
    ///   * On the FIRST `Full` (`fetch_add` returns 0): emits one
    ///     `warn!` announcing that the helper's queue is backed up.
    ///   * On subsequent `Full`s: silently bumps the counter — the
    ///     summary on recovery covers them.
    ///   * On the first `Ok` after at least one drop (`swap` returns
    ///     >0): emits one `info!` reporting the total dropped chunks
    ///     and that backpressure has cleared.
    ///
    /// This gives operators exactly one log line per stall start and
    /// one per stall end, with the count in between, regardless of
    /// how many chunks were dropped.
    consecutive_drops: Arc<std::sync::atomic::AtomicU64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct LiveRouteKey {
    agent_instance_id: AgentInstanceId,
    session_id: acp::schema::v1::SessionId,
}

impl LiveRouteKey {
    fn new(agent_instance_id: AgentInstanceId, session_id: acp::schema::v1::SessionId) -> Self {
        Self {
            agent_instance_id,
            session_id,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct InteractionRouteKey {
    identity: crate::session_registry::SessionIdentity,
    agent_instance_id: AgentInstanceId,
}

struct InteractionEpoch {
    epoch: u64,
    tokens: HashSet<String>,
}

#[derive(Default)]
struct InteractionLedger {
    next_epoch: u64,
    routes: HashMap<InteractionRouteKey, InteractionEpoch>,
}

impl InteractionLedger {
    fn begin(&mut self, route: InteractionRouteKey, token: String) -> u64 {
        let epoch = if let Some(active) = self.routes.get_mut(&route) {
            active.tokens.insert(token);
            return active.epoch;
        } else {
            self.next_epoch = self.next_epoch.saturating_add(1).max(1);
            self.next_epoch
        };
        self.routes.insert(
            route,
            InteractionEpoch {
                epoch,
                tokens: HashSet::from([token]),
            },
        );
        epoch
    }

    fn remove_token(&mut self, route: &InteractionRouteKey, epoch: u64, token: &str) -> bool {
        let Some(active) = self.routes.get_mut(route) else {
            return false;
        };
        if active.epoch != epoch || !active.tokens.remove(token) {
            return false;
        }
        let empty = active.tokens.is_empty();
        if empty {
            self.routes.remove(route);
        }
        empty
    }

    fn active_epoch_for(&self, identity: &crate::session_registry::SessionIdentity) -> Option<u64> {
        let mut matches = self
            .routes
            .iter()
            .filter(|(route, _)| &route.identity == identity)
            .map(|(_, active)| active.epoch);
        let epoch = matches.next()?;
        matches.next().is_none().then_some(epoch)
    }
}

struct InteractionFinish {
    identity: crate::session_registry::SessionIdentity,
    epoch: u64,
    epoch_empty: bool,
}

struct InteractionLease {
    ledger: Arc<std::sync::Mutex<InteractionLedger>>,
    route: InteractionRouteKey,
    epoch: u64,
    token: Option<String>,
}

impl InteractionLease {
    fn begin(
        ledger: Arc<std::sync::Mutex<InteractionLedger>>,
        route: InteractionRouteKey,
        token: String,
    ) -> Self {
        let epoch = ledger
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .begin(route.clone(), token.clone());
        Self {
            ledger,
            route,
            epoch,
            token: Some(token),
        }
    }

    fn epoch(&self) -> u64 {
        self.epoch
    }

    fn finish(mut self) -> InteractionFinish {
        let token = self.token.take().expect("interaction lease finished once");
        let epoch_empty = self
            .ledger
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove_token(&self.route, self.epoch, &token);
        InteractionFinish {
            identity: self.route.identity.clone(),
            epoch: self.epoch,
            epoch_empty,
        }
    }
}

impl Drop for InteractionLease {
    fn drop(&mut self) {
        let Some(token) = self.token.take() else {
            return;
        };
        self.ledger
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove_token(&self.route, self.epoch, &token);
    }
}

fn bind_interaction_epoch(
    ledger: &Arc<std::sync::Mutex<InteractionLedger>>,
    event: &mut crate::agent_sessions::SessionEvent,
) {
    let crate::agent_sessions::SessionEvent::QualifiedHook {
        identity,
        event:
            crate::agent_sessions::QualifiedHookActivity::Notification {
                interaction_candidate: true,
                interaction_epoch,
                ..
            },
        ..
    } = event
    else {
        return;
    };
    if interaction_epoch.is_none() {
        *interaction_epoch = ledger
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .active_epoch_for(identity);
    }
}

#[derive(Default)]
struct LiveRouteTable {
    routes: HashMap<LiveRouteKey, HelperRoute>,
}

impl LiveRouteTable {
    fn get(&self, session_id: &acp::schema::v1::SessionId) -> Option<&HelperRoute> {
        let mut matches = self
            .routes
            .iter()
            .filter(|(key, _)| &key.session_id == session_id)
            .map(|(_, route)| route);
        let route = matches.next()?;
        matches.next().is_none().then_some(route)
    }

    fn get_for_instance(
        &self,
        session_id: &acp::schema::v1::SessionId,
        agent_instance_id: AgentInstanceId,
    ) -> Option<&HelperRoute> {
        self.routes
            .get(&LiveRouteKey::new(agent_instance_id, session_id.clone()))
    }

    fn get_for_helper(
        &self,
        session_id: &acp::schema::v1::SessionId,
        helper_id: HelperId,
    ) -> Option<&HelperRoute> {
        let mut matches = self
            .routes
            .iter()
            .filter(|(key, route)| &key.session_id == session_id && route.helper_id == helper_id)
            .map(|(_, route)| route);
        let route = matches.next()?;
        matches.next().is_none().then_some(route)
    }

    fn insert(
        &mut self,
        session_id: acp::schema::v1::SessionId,
        route: HelperRoute,
    ) -> Option<HelperRoute> {
        self.routes.insert(
            LiveRouteKey::new(route.agent_instance_id, session_id),
            route,
        )
    }

    fn remove(&mut self, session_id: &acp::schema::v1::SessionId) -> Option<HelperRoute> {
        let mut matches = self
            .routes
            .keys()
            .filter(|key| &key.session_id == session_id);
        let key = matches.next()?.clone();
        if matches.next().is_some() {
            return None;
        }
        self.routes.remove(&key)
    }

    fn remove_for_instance(
        &mut self,
        session_id: &acp::schema::v1::SessionId,
        agent_instance_id: AgentInstanceId,
    ) -> Option<HelperRoute> {
        self.routes
            .remove(&LiveRouteKey::new(agent_instance_id, session_id.clone()))
    }

    fn contains_key(&self, session_id: &acp::schema::v1::SessionId) -> bool {
        self.routes.keys().any(|key| &key.session_id == session_id)
    }

    fn iter(&self) -> impl Iterator<Item = (&acp::schema::v1::SessionId, &HelperRoute)> {
        self.routes
            .iter()
            .map(|(key, route)| (&key.session_id, route))
    }

    fn iter_qualified(&self) -> impl Iterator<Item = (&LiveRouteKey, &HelperRoute)> {
        self.routes.iter()
    }

    fn keys(&self) -> impl Iterator<Item = &acp::schema::v1::SessionId> {
        self.routes.keys().map(|key| &key.session_id)
    }

    fn len(&self) -> usize {
        self.routes.len()
    }

    fn is_empty(&self) -> bool {
        self.routes.is_empty()
    }
}

impl std::ops::Index<&acp::schema::v1::SessionId> for LiveRouteTable {
    type Output = HelperRoute;

    fn index(&self, session_id: &acp::schema::v1::SessionId) -> &Self::Output {
        self.get(session_id)
            .expect("raw SessionId must resolve to exactly one live route")
    }
}

type PendingUsage = (HelperId, acp::schema::v1::SessionNotification);

#[derive(Default)]
struct PendingUsageTable {
    entries: HashMap<LiveRouteKey, PendingUsage>,
}

impl PendingUsageTable {
    #[cfg(test)]
    fn insert(
        &mut self,
        session_id: acp::schema::v1::SessionId,
        value: PendingUsage,
    ) -> Option<PendingUsage> {
        self.insert_for_instance(session_id, AgentInstanceId::nil(), value)
    }

    fn insert_for_instance(
        &mut self,
        session_id: acp::schema::v1::SessionId,
        agent_instance_id: AgentInstanceId,
        value: PendingUsage,
    ) -> Option<PendingUsage> {
        self.entries
            .insert(LiveRouteKey::new(agent_instance_id, session_id), value)
    }

    fn get_for_instance(
        &self,
        session_id: &acp::schema::v1::SessionId,
        agent_instance_id: AgentInstanceId,
    ) -> Option<&PendingUsage> {
        self.entries
            .get(&LiveRouteKey::new(agent_instance_id, session_id.clone()))
    }

    #[cfg(test)]
    fn get(&self, session_id: &acp::schema::v1::SessionId) -> Option<&PendingUsage> {
        let mut matches = self
            .entries
            .iter()
            .filter(|(key, _)| &key.session_id == session_id)
            .map(|(_, value)| value);
        let value = matches.next()?;
        matches.next().is_none().then_some(value)
    }

    fn remove_for_instance(
        &mut self,
        session_id: &acp::schema::v1::SessionId,
        agent_instance_id: AgentInstanceId,
    ) -> Option<PendingUsage> {
        self.entries
            .remove(&LiveRouteKey::new(agent_instance_id, session_id.clone()))
    }

    fn remove_all(&mut self, session_id: &acp::schema::v1::SessionId) {
        self.entries.retain(|key, _| &key.session_id != session_id);
    }

    #[cfg(test)]
    fn contains_key(&self, session_id: &acp::schema::v1::SessionId) -> bool {
        self.entries.keys().any(|key| &key.session_id == session_id)
    }

    fn take_for_helper(&mut self, helper_id: HelperId) -> Vec<PendingUsage> {
        let keys = self
            .entries
            .iter()
            .filter_map(|(key, (owner, _))| (*owner == helper_id).then(|| key.clone()))
            .collect::<Vec<_>>();
        keys.into_iter()
            .filter_map(|key| self.entries.remove(&key))
            .collect()
    }
}

#[derive(Default)]
struct SessionLifecycleGateTable {
    raw_barriers: HashMap<acp::schema::v1::SessionId, Weak<tokio::sync::RwLock<()>>>,
    exact_gates: HashMap<LiveRouteKey, Weak<tokio::sync::Mutex<()>>>,
}

#[derive(Clone)]
enum SessionLifecycleGate {
    Legacy {
        raw_barrier: Arc<tokio::sync::RwLock<()>>,
    },
    Exact {
        raw_barrier: Arc<tokio::sync::RwLock<()>>,
        exact_gate: Arc<tokio::sync::Mutex<()>>,
    },
}

enum SessionLifecycleGuard {
    Legacy {
        _raw_barrier: tokio::sync::OwnedRwLockWriteGuard<()>,
    },
    Exact {
        _raw_barrier: tokio::sync::OwnedRwLockReadGuard<()>,
        _exact_gate: tokio::sync::OwnedMutexGuard<()>,
    },
}

impl SessionLifecycleGate {
    async fn lock(&self) -> SessionLifecycleGuard {
        match self {
            Self::Legacy { raw_barrier } => SessionLifecycleGuard::Legacy {
                _raw_barrier: Arc::clone(raw_barrier).write_owned().await,
            },
            Self::Exact {
                raw_barrier,
                exact_gate,
            } => {
                let raw_barrier = Arc::clone(raw_barrier).read_owned().await;
                let exact_gate = Arc::clone(exact_gate).lock_owned().await;
                SessionLifecycleGuard::Exact {
                    _raw_barrier: raw_barrier,
                    _exact_gate: exact_gate,
                }
            }
        }
    }
}

/// State shared between the master's `acp::Client` impl (receives
/// notifications from the agent CLI) and each helper's `acp::Agent`
/// impl (receives requests from one helper).
struct MasterStateInner {
    startup_registry: Arc<crate::agent_lifecycle::StartupRegistry>,
    native_observation_receiver_generation: Option<u64>,
    native_observation_listener_ready: std::sync::atomic::AtomicBool,
    /// Weak cache of lifecycle gates. Qualified operations share a raw-ID
    /// read barrier and take an instance-specific mutex, so equal raw IDs from
    /// different agent processes can proceed independently. Legacy raw-ID
    /// operations take the write barrier and conservatively exclude every
    /// qualified operation for that raw ID.
    session_lifecycle_gates: Mutex<SessionLifecycleGateTable>,
    /// Raw session identities currently being resumed from the sidebar. This
    /// reservation spans the terminal request without holding a lifecycle
    /// gate, so hook events can bind the session while tab creation is pending.
    pending_sidebar_resumes: std::sync::Mutex<SidebarResumeReservations>,
    /// Routes inbound traffic from the agent CLI back to the helper
    /// that owns the session. Inserted by the helper's `new_session`
    /// / `load_session` handlers atomically (before responding to
    /// the helper), so no race window.
    ///
    /// `HelperRoute.helper_id` lets `drop_sessions_for_helper` reap
    /// every session belonging to a disconnecting helper without a
    /// secondary index. Without that cleanup the map would grow
    /// unboundedly across the master's lifetime — each closed pane
    /// leaves a dead `SessionId` behind, and every future
    /// notification for it lights up a "helper notification channel
    /// closed" warning.
    ///
    /// `HelperRoute.notif_tx` is a **bounded** mpsc with capacity
    /// `NOTIF_CHANNEL_CAPACITY`. Chunk-streaming notifications are
    /// high-rate, so an unbounded channel would let memory grow without
    /// bound if a helper's pipe write stalls. On a full channel we
    /// drop the notification + log a warning (see
    /// `MasterClient::session_notification`) rather than
    /// `await`-blocking the agent CLI's I/O loop — head-of-line
    /// blocking would freeze notification delivery for every other
    /// helper sharing this master.
    session_to_helper: Mutex<LiveRouteTable>,
    session_mcp_endpoints: session_mcp::Endpoints,
    session_mcp_capabilities: session_mcp::CapabilityRegistry,
    interactions: Arc<std::sync::Mutex<InteractionLedger>>,
    /// Latest Usage waiting for its owning helper. Context is replaced by
    /// SessionId while an omitted optional cost is retained from an
    /// undelivered prior update.
    pending_usage: Mutex<PendingUsageTable>,
    usage_generation: watch::Sender<u64>,
    /// Authoritative live-session set, owned by master. Mirrors what
    /// helpers learn via ext-notifications and what the session management view sees
    /// via the standard ACP `session/list` request. Kept beside
    /// `session_to_helper` (rather than fused with it) so the
    /// per-row metadata that `SessionInfo` carries — cwd, future
    /// title/updated_at — has a typed home that isn't intertwined
    /// with notification-channel plumbing.
    ///
    /// Route-mutation lock ordering is per-session lifecycle gate, then
    /// `session_to_helper`, then subordinate state such as `registry`.
    /// Route reads do not need the lifecycle gate.
    pub(crate) registry: Arc<dyn crate::session_registry::SessionRegistry>,
    session_activation_receipts: Mutex<HashMap<String, SessionActivationReceipt>>,
    /// Per-helper subscribers for `intellterm.wta/*` ExtNotifications
    /// fanned out from master. Populated by `serve_helper` on connect
    /// and removed on disconnect (or whenever a send fails). Keyed by
    /// `HelperId` rather than `SessionId` because the deltas being
    /// broadcast are *about* SessionIds (added/removed) and every
    /// helper learns the full live set.
    ///
    /// Independent lock from `session_to_helper` and `registry`: the
    /// broadcast path (`broadcast_ext_to_helpers`) only takes this
    /// one, so it never blocks per-session routing or per-row reads
    /// of the registry.
    pub(crate) helper_ext_subscribers:
        Mutex<HashMap<HelperId, mpsc::UnboundedSender<acp::schema::v1::ExtNotification>>>,
    agent_authentication: Mutex<HashMap<AgentInstanceId, Arc<AgentAuthenticationBridge>>>,
    /// Shared `WtChannel` for outbound wtcli/COM calls — currently
    /// used only for `intellterm.wta/focus_session` (resolves a
    /// SessionId → pane_session_id via `registry`, then issues
    /// `request("focus_pane", { session_id: <pane_guid> })`).
    ///
    /// `Option` so unit tests can construct a `MasterStateInner`
    /// without spinning up a real wtcli channel; production sets
    /// `Some(Arc::new(CliChannel::connect().await?))` in
    /// `run_master_mode`. When `None`, `handle_focus_session` returns
    /// a structured `acp::Error` so the helper can fall back to its
    /// legacy resume path.
    pub(crate) wt: Option<Arc<dyn crate::shell::wt_channel::WtChannel>>,
    /// The pool of agent CLI subprocesses master is multiplexing,
    /// keyed by agent identity, execution source, and command line
    /// (`AgentCmdKey`). Installed, policy-allowed native host agents are
    /// initialized in the background at master startup. Other selections are
    /// populated on demand: a helper declares its agent *id* in the `initialize`
    /// handshake (`_meta.wta.agent_id`), the master reconstructs the
    /// command from that id (`agent_registry::build_acp_command`), and
    /// `get_or_spawn_agent` spawns the CLI on first use and reuses it for
    /// every later helper that resolves to the same identity, source, and
    /// command line. The key is always master-derived, never a string off
    /// the pipe.
    /// This is what lets one tab run Gemini while another runs Claude in
    /// the same window.
    ///
    /// Each value is an `Arc<OnceCell<…>>` so two helpers racing the
    /// *same* new agent serialize on that key's init (one spawns, the
    /// other awaits the same `AgentCli`), while helpers for *different*
    /// agents spawn in parallel — we hold the outer `Mutex` only long
    /// enough to get/insert the `OnceCell`, never across the spawn.
    ///
    /// **Pool eviction policy:** bound agents stay warm while helpers, live
    /// routes, or orphaned sessions depend on them; idle unbound non-`model:`
    /// agents are evicted after `CHAT_AGENT_IDLE_TTL` (`60s`), while
    /// `model:`-scoped entries retire immediately once unbound. An agent that
    /// crashes is reaped and removed by `reap_agent`; its slot is refilled
    /// lazily on the next helper request.
    pub(crate) agents: Mutex<HashMap<AgentCmdKey, AgentCell>>,
    agent_unbound_since: Mutex<HashMap<AgentInstanceId, tokio::time::Instant>>,
    history_sources: Mutex<HashMap<AgentCmdKey, Arc<HistorySource>>>,
    prompted_agent_pane_sessions: Mutex<HashMap<acp::schema::v1::SessionId, PromptedTitleWatch>>,
    history_refresh: Arc<Mutex<()>>,
    history_discovery_state: std::sync::atomic::AtomicU8,
    history_discovery_full_requested: std::sync::atomic::AtomicBool,
    history_discovery_pending_steps: std::sync::atomic::AtomicUsize,
    history_discovery_errors: Mutex<HashMap<AgentCmdKey, HistoryRefreshFailure>>,
    history_discovery_retries: Mutex<HashMap<AgentCmdKey, HistoryRefreshState>>,
    history_queries: Mutex<HashMap<AgentCmdKey, Arc<Mutex<HistoryRefreshState>>>>,
    #[cfg(test)]
    wsl_distro_probe: Mutex<Option<crate::agent_source::WslDistroSnapshot>>,
    history_status: watch::Sender<HistorySyncStatus>,
    history_status_gate: Mutex<()>,
    helper_roles: Mutex<HashMap<HelperId, HelperRole>>,
    /// Master-only BYOK configurations keyed by the credential-free selection
    /// ID. A changed endpoint/model/credential reference advances the
    /// generation and therefore gets a new agent-pool entry.
    custom_model_generations: Mutex<HashMap<String, CustomModelGeneration>>,
    /// Fallback agent command line + id for helpers that don't declare
    /// their own in `_meta.wta` (older helper builds, or the rare
    /// manual launch). Comes from the master's own `--agent` / `--agent-id`,
    /// which the C++ side still passes as the global default. This command
    /// is **trusted** (it came from the master's own argv, not the pipe),
    /// so a rejected/unknown helper request safely falls back to it.
    pub(crate) default_agent_cmd: String,
    pub(crate) default_agent_id: Option<String>,
    /// Only the master's host settings projection can establish discovery authority.
    custom_agent_commands: Mutex<CustomAcpCatalog>,
    /// Allowlist of agent ids a helper may select over the pipe, from the
    /// host's GPO-filtered set (`--allowed-agent-ids`). `None` = the flag was
    /// absent (manual runs / older hosts): any *known* agent id is accepted.
    /// `Some(set)` = the flag was supplied, honored fail-closed: only ids in
    /// `set` are honored; any other id (and *every* id when `set` is empty)
    /// falls back to the trusted default. Either way the master reconstructs
    /// the command from the id and never spawns a string taken off the pipe.
    pub(crate) allowed_agent_ids: Option<std::collections::HashSet<String>>,
    /// Per-helper tab/session ownership metadata, keyed by `HelperId`.
    ///
    /// Populated/refreshed by the `new_session` + `load_session`
    /// handlers, which see the helper-supplied `_meta.wta.owner_tab_id`
    /// and the resulting `SessionId`. Close-by-tab uses it to find the
    /// exact helper/session pair even while a session transaction is in
    /// flight. One entry per helper; `last_session_id` is the most
    /// recently created or loaded session.
    ///
    /// Independent lock from `session_to_helper` so the per-session
    /// routing hot path never contends on it.
    pub(crate) helper_meta: Mutex<HashMap<HelperId, HelperRecoveryMeta>>,
    /// Serializes publication and rename of helper/tab ownership across the
    /// pending transaction map, recovery metadata, and retirement fences.
    tab_ownership_gate: Mutex<()>,
    /// Helpers whose pipe connected before a tab retirement fence. Membership
    /// gives retirement an explicit helper generation boundary even when the
    /// helper has not published its tab owner yet.
    connected_helpers: Mutex<HashSet<HelperId>>,
    /// Active process-wide retirement generation. Helpers admitted while this
    /// fence is active join the outgoing generation before they can publish an
    /// owner or start a session transaction.
    all_retirement_fence: Mutex<AllRetirementFence>,
    /// Destructive retirement fences keyed by stable tab id. A fence blocks
    /// the outgoing helper generation through completion and is consumed by
    /// its disconnect or by the first post-completion replacement helper.
    tab_retirement_fences: Mutex<HashMap<String, TabRetirementFence>>,
    /// Stable-id moves for active tab retirement transactions. Entries exist
    /// only while an operation still needs to follow a tab across a drag.
    tab_retirement_rekeys: Mutex<HashMap<String, String>>,
    /// Retired tab ids that an ownerless connected helper could still claim.
    /// State is bounded per HelperId; overflow conservatively denies that
    /// connection's first owner publication instead of evicting safety.
    unresolved_owner_retirements: Mutex<HashMap<HelperId, OwnerlessRetirementSafety>>,
    /// Helpers with a session/new or session/load transaction in flight.
    /// Tab-close keeps their recovery metadata until the response arrives so
    /// the newly created/loaded session can be closed before it is exposed.
    pending_session_helpers: Mutex<HashMap<HelperId, Option<String>>>,
    /// Unbound session MCP capability owned by each in-flight session
    /// transaction. Retirement can revoke it before the provider responds.
    pending_session_mcp: Mutex<HashMap<HelperId, session_mcp::PendingCapability>>,
    /// Helpers whose owning tab was destroyed while a session transaction was
    /// in flight. The transaction checks this before committing its response.
    closing_session_helpers: Mutex<HashSet<HelperId>>,
    /// Closing helpers participating in a destructive retirement. For
    /// `scope=all`, every helper connected at operation start is captured here
    /// even if it has not published owner metadata yet. HelperIds are unique
    /// for the master lifetime, so later replacement helpers are not blocked.
    /// Late session results use logical fallback instead of preserving routes.
    destructive_session_helpers: Mutex<HashSet<HelperId>>,
    /// Destructive helpers whose retirement transaction is still collecting
    /// late session cleanup outcomes. Unlike the destructive tombstone, this
    /// entry is removed by the forced cleanup epilogue.
    active_retirement_helpers: Mutex<HashSet<HelperId>>,
    /// Physical/logical outcome produced by a late session transaction.
    closing_session_results: Mutex<HashMap<HelperId, ReplacedSessionCleanup>>,
    /// Wakes destructive retirement transactions waiting for an in-flight
    /// session/new or session/load to consume its closing marker.
    session_transaction_changed: tokio::sync::Notify,
    /// Process-wide idempotency state for Terminal retirement transactions.
    retirement_operations: Mutex<HashMap<String, RetirementOperationState>>,
    #[cfg(test)]
    retirement_completion_tx: Mutex<Option<mpsc::UnboundedSender<serde_json::Value>>>,
    #[cfg(test)]
    retirement_pending_timeout: std::time::Duration,
    #[cfg(test)]
    disconnect_orphan_publication_pause: Mutex<Option<Arc<DisconnectOrphanPublicationPause>>>,
    #[cfg(test)]
    reap_agent_orphan_cleanup_pause: Mutex<Option<Arc<ReapAgentOrphanCleanupPause>>>,
    #[cfg(test)]
    deferred_retirement_cleanup_complete: tokio::sync::Notify,
    /// Session ids claimed by an *authoritative* producer — a native agent hook
    /// (arrives via `intellterm.wta/session_hook`) or an ACP agent-pane
    /// session (driven by ACP `session/*`), both of which fully own binding and
    /// activity. The hookless file watcher is a **fallback** only: once a session
    /// id appears here, its watcher-emitted events are dropped in
    /// [`apply_watcher_event`] so hooks and the watcher never double-track the
    /// same session.
    ///
    /// Grow-only for the master's lifetime: a dead session id costs a few bytes
    /// and re-adding is idempotent, so no eviction is needed. Independent lock —
    /// touched only on the session_hook ingest path and the watcher apply path.
    hook_owned: Mutex<HashSet<crate::session_registry::SessionIdentity>>,
    /// Sessions loaded on a shared agent CLI whose owning helper has
    /// disconnected (its tab/pane closed) — the CLI keeps them loaded as
    /// "orphans". Keyed by `AgentCmdKey` so orphans belong to a specific
    /// agent CLI, never a global pool: a window can run Copilot in one tab
    /// and Gemini in another, and reaping one must not affect the other.
    ///
    /// When a helper resumes such a session (`--initial-load-session-id`
    /// re-warm or `/restart`), `load_session` re-binds routing to the new
    /// helper *directly* — no fresh `session/load` — because the CLI already
    /// has it (a re-load would be rejected "already loaded", or, if the
    /// orphan turn is still running, wedge behind it and hang the pane on
    /// "Resuming…"). Only recorded while the owning CLI *instance* is still
    /// the live pool entry (checked under the `agents` lock), and `reap_agent`
    /// drops just that agent's set on CLI death, so a crashed-and-respawned CLI
    /// under the same command line never re-binds to a session it never had —
    /// such a resume falls back to a real `session/load` from disk.
    orphaned_sessions: Mutex<HashMap<AgentCmdKey, HashSet<acp::schema::v1::SessionId>>>,
    /// Generations whose initializer was cancelled before its `OnceCell`
    /// published a value. This uses a synchronous mutex so the initializer's
    /// drop guard can tombstone the generation before `get_or_try_init` wakes
    /// queued waiters.
    retired_agent_cells: std::sync::Mutex<Vec<WeakAgentCell>>,
    /// Stable tab identity retained when a helper disconnect wins the race
    /// against the terminal's close-by-tab request. This lets a surviving
    /// helper physically close the now-orphaned ACP session milliseconds later.
    orphaned_tabs: Mutex<HashMap<String, (AgentCmdKey, HelperId, acp::schema::v1::SessionId)>>,
    /// #266 born-bound sessions (WTA-launched delegate/resume — copilot/claude/
    /// gemini). **Binding-only**: unlike `hook_owned`, the file watcher may
    /// still supply STATUS for these when no real hook is installed
    /// (activity-only, never re-binding the pane). A subsequent real hook moves
    /// the session into `hook_owned` and out of here, after which the watcher
    /// fully backs off.
    born_bound: Mutex<HashSet<acp::schema::v1::SessionId>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HelperRole {
    Agent,
    SidebarHistoryControl,
}

#[cfg(test)]
#[derive(Default)]
struct DisconnectOrphanPublicationPause {
    routes_dropped: tokio::sync::Notify,
    resume_publication: tokio::sync::Notify,
}

#[cfg(test)]
#[derive(Default)]
struct ReapAgentOrphanCleanupPause {
    agent_removed: tokio::sync::Notify,
    resume_cleanup: tokio::sync::Notify,
}

async fn session_lifecycle_gate(
    state: &MasterStateInner,
    session_id: &acp::schema::v1::SessionId,
) -> SessionLifecycleGate {
    let mut gates = state.session_lifecycle_gates.lock().await;
    gates
        .raw_barriers
        .retain(|_, barrier| barrier.strong_count() > 0);
    gates.exact_gates.retain(|_, gate| gate.strong_count() > 0);
    let raw_barrier = gates
        .raw_barriers
        .get(session_id)
        .and_then(Weak::upgrade)
        .unwrap_or_else(|| {
            let barrier = Arc::new(tokio::sync::RwLock::new(()));
            gates
                .raw_barriers
                .insert(session_id.clone(), Arc::downgrade(&barrier));
            barrier
        });
    SessionLifecycleGate::Legacy { raw_barrier }
}

async fn session_lifecycle_gate_for_instance(
    state: &MasterStateInner,
    session_id: &acp::schema::v1::SessionId,
    agent_instance_id: AgentInstanceId,
) -> SessionLifecycleGate {
    let mut gates = state.session_lifecycle_gates.lock().await;
    gates
        .raw_barriers
        .retain(|_, barrier| barrier.strong_count() > 0);
    gates.exact_gates.retain(|_, gate| gate.strong_count() > 0);
    let raw_barrier = gates
        .raw_barriers
        .get(session_id)
        .and_then(Weak::upgrade)
        .unwrap_or_else(|| {
            let barrier = Arc::new(tokio::sync::RwLock::new(()));
            gates
                .raw_barriers
                .insert(session_id.clone(), Arc::downgrade(&barrier));
            barrier
        });
    let key = LiveRouteKey::new(agent_instance_id, session_id.clone());
    let exact_gate = gates
        .exact_gates
        .get(&key)
        .and_then(Weak::upgrade)
        .unwrap_or_else(|| {
            let gate = Arc::new(tokio::sync::Mutex::new(()));
            gates.exact_gates.insert(key, Arc::downgrade(&gate));
            gate
        });
    SessionLifecycleGate::Exact {
        raw_barrier,
        exact_gate,
    }
}

async fn bind_session_route(
    state: &MasterStateInner,
    session_id: acp::schema::v1::SessionId,
    route: HelperRoute,
) -> usize {
    let gate =
        session_lifecycle_gate_for_instance(state, &session_id, route.agent_instance_id).await;
    let _guard = gate.lock().await;
    let mut routes = state.session_to_helper.lock().await;
    let mut pending_usage = state.pending_usage.lock().await;
    pending_usage.remove_for_instance(&session_id, route.agent_instance_id);
    routes.insert(session_id, route);
    routes.len()
}

async fn swap_session_route(
    state: &MasterStateInner,
    session_id: acp::schema::v1::SessionId,
    route: HelperRoute,
) -> Option<HelperRoute> {
    let gate =
        session_lifecycle_gate_for_instance(state, &session_id, route.agent_instance_id).await;
    let _guard = gate.lock().await;
    let mut routes = state.session_to_helper.lock().await;
    state
        .pending_usage
        .lock()
        .await
        .remove_for_instance(&session_id, route.agent_instance_id);
    routes.insert(session_id, route)
}

async fn rollback_swapped_session_route(
    state: &MasterStateInner,
    helper_id: HelperId,
    agent_instance_id: AgentInstanceId,
    session_id: &acp::schema::v1::SessionId,
    previous: Option<HelperRoute>,
) -> SwappedSessionRouteRollback {
    let gate = session_lifecycle_gate_for_instance(state, session_id, agent_instance_id).await;
    let _guard = gate.lock().await;
    let mut routes = state.session_to_helper.lock().await;
    rollback_swapped_session_route_locked(&mut routes, helper_id, session_id, previous)
}

async fn rollback_orphan_rebind(
    state: &MasterStateInner,
    helper_id: HelperId,
    agent_key: &AgentCmdKey,
    expected_agent_instance_id: AgentInstanceId,
    session_id: &acp::schema::v1::SessionId,
    previous: Option<HelperRoute>,
) -> SwappedSessionRouteRollback {
    let gate = session_lifecycle_gate(state, session_id).await;
    let _guard = gate.lock().await;
    let (rollback, route_absent) = {
        let mut routes = state.session_to_helper.lock().await;
        let rollback =
            rollback_swapped_session_route_locked(&mut routes, helper_id, session_id, previous);
        (rollback, !routes.contains_key(session_id))
    };
    if rollback == SwappedSessionRouteRollback::Restored && route_absent {
        let agents = state.agents.lock().await;
        let expected_instance_is_current = agents
            .get(agent_key)
            .and_then(|cell| cell.get())
            .is_some_and(|agent| agent.instance_id == expected_agent_instance_id);
        if expected_instance_is_current {
            state
                .orphaned_sessions
                .lock()
                .await
                .entry(agent_key.clone())
                .or_default()
                .insert(session_id.clone());
        }
    }
    rollback
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SwappedSessionRouteRollback {
    Restored,
    OwnershipChanged {
        current_agent_instance_id: Option<AgentInstanceId>,
    },
}

fn rollback_swapped_session_route_locked(
    routes: &mut LiveRouteTable,
    helper_id: HelperId,
    session_id: &acp::schema::v1::SessionId,
    previous: Option<HelperRoute>,
) -> SwappedSessionRouteRollback {
    let current_agent_instance_id = routes
        .get_for_helper(session_id, helper_id)
        .map(|route| route.agent_instance_id);
    let Some(current_agent_instance_id) = current_agent_instance_id else {
        return SwappedSessionRouteRollback::OwnershipChanged {
            current_agent_instance_id: routes.get(session_id).map(|route| route.agent_instance_id),
        };
    };
    if let Some(previous) = previous {
        routes.insert(session_id.clone(), previous);
    } else {
        routes.remove_for_instance(session_id, current_agent_instance_id);
    }
    SwappedSessionRouteRollback::Restored
}

// Copilot occasionally needs several seconds to unwind a cancelled turn or
// per-session MCP process before acknowledging session/close. Keep this below
// the E2E/user-visible 20s teardown budget while avoiding a false orphan leak
// on transient 5s stalls observed in live runs. SharedWta.cpp keeps pane-driven
// master teardown alive for 16s; keep that grace strictly above this timeout.
const SESSION_CLOSE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);
const RETIREMENT_COMPLETION_TTL: std::time::Duration = std::time::Duration::from_secs(5 * 60);
const RETIREMENT_COMPLETION_CAP: usize = 256;
const OWNERLESS_RETIREMENT_TARGET_CAP: usize = 32;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReplacedSessionCleanup {
    NotOwned,
    PhysicallyClosed,
    LogicalFallback,
}

/// Close and retire one session owned by a helper.
///
/// The per-SessionId lifecycle gate stays held across ownership validation,
/// the bounded `session/close` RPC (or unsupported-agent cancel fallback), all
/// WTA cleanup, and removal broadcasts. The global route lock is held only for
/// short map operations, so agent callbacks can still perform route lookups
/// while the close response is pending.
async fn close_and_retire_replaced_session(
    state: &MasterStateInner,
    helper_id: HelperId,
    agent: &AgentCli,
    session_id: &acp::schema::v1::SessionId,
    timeout: std::time::Duration,
) -> acp::Result<ReplacedSessionCleanup> {
    close_and_retire_owned_session(
        state,
        helper_id,
        agent,
        session_id,
        tokio::time::Instant::now() + timeout,
        false,
    )
    .await
}

fn session_identity_for_agent(
    agent: &AgentCli,
    session_id: &acp::schema::v1::SessionId,
) -> crate::session_registry::SessionIdentity {
    crate::session_registry::SessionIdentity {
        session_id: session_id.clone(),
        history_key: crate::session_registry::HistoryRowKey::new(
            &agent.resolved_agent_id,
            agent.source.session_location(),
            session_id.to_string(),
            None,
        ),
    }
}

async fn begin_interaction(
    state: &MasterStateInner,
    route: &LiveRouteKey,
    token: String,
) -> Option<InteractionLease> {
    let agent = state
        .agents
        .lock()
        .await
        .values()
        .filter_map(|agent| agent.get())
        .find(|agent| agent.instance_id == route.agent_instance_id)
        .cloned()?;
    let identity = session_identity_for_agent(&agent, &route.session_id);
    state.registry.lookup_identity(&identity).await?;
    let lease = InteractionLease::begin(
        Arc::clone(&state.interactions),
        InteractionRouteKey {
            identity: identity.clone(),
            agent_instance_id: route.agent_instance_id,
        },
        token,
    );
    state
        .registry
        .bind_interaction_attention(&identity, lease.epoch())
        .await;
    Some(lease)
}

async fn finish_interaction(state: &MasterStateInner, lease: Option<InteractionLease>) {
    let Some(lease) = lease else {
        return;
    };
    let finished = lease.finish();
    if finished.epoch_empty
        && state
            .registry
            .finish_interaction_attention(&finished.identity, finished.epoch)
            .await
    {
        broadcast_session_status_change(state, Some(finished.identity.session_id.0.as_ref())).await;
    }
}

fn is_live_routed_registry_row(row: &crate::session_registry::SessionInfo) -> bool {
    !matches!(
        row.status,
        Some(
            crate::agent_sessions::AgentStatus::Historical
                | crate::agent_sessions::AgentStatus::Ended
        )
    )
}

async fn remove_routed_registry_identity(
    state: &MasterStateInner,
    identity: &crate::session_registry::SessionIdentity,
) -> bool {
    let removed = state
        .registry
        .remove_identity_if(identity, &is_live_routed_registry_row)
        .await;
    if removed.is_none() {
        tracing::warn!(
            target: "master_retirement",
            session_id = %identity.session_id,
            history_key = ?identity.history_key,
            "exact routed registry row was not present during retirement; notifying mirrors from route identity"
        );
    }
    broadcast_ext_to_helpers(
        state,
        crate::session_registry::build_session_removed_notification(identity),
    )
    .await;
    removed.is_some()
}

async fn live_route_survives_identity(
    state: &MasterStateInner,
    identity: &crate::session_registry::SessionIdentity,
) -> bool {
    let agent_instance_ids = {
        let routes = state.session_to_helper.lock().await;
        routes
            .iter_qualified()
            .filter(|(key, _)| key.session_id == identity.session_id)
            .map(|(key, _)| key.agent_instance_id)
            .collect::<Vec<_>>()
    };
    if agent_instance_ids.is_empty() {
        return false;
    }
    let agents = state.agents.lock().await;
    agent_instance_ids.into_iter().any(|instance_id| {
        agents
            .values()
            .filter_map(|cell| cell.get())
            .find(|agent| agent.instance_id == instance_id)
            .is_some_and(|agent| {
                session_identity_for_agent(agent, &identity.session_id) == *identity
            })
    })
}

async fn retire_exact_session_state_gate_held(
    state: &MasterStateInner,
    route_key: &LiveRouteKey,
    identity: Option<&crate::session_registry::SessionIdentity>,
) {
    state
        .pending_usage
        .lock()
        .await
        .remove_for_instance(&route_key.session_id, route_key.agent_instance_id);
    state
        .session_mcp_capabilities
        .remove_for_instance(&route_key.session_id, route_key.agent_instance_id)
        .await;
    let mut registry_retired = false;
    if let Some(identity) = identity {
        if live_route_survives_identity(state, identity).await {
            tracing::info!(
                target: "master_retirement",
                session_id = %identity.session_id,
                history_key = ?identity.history_key,
                retired_agent_instance_id = %route_key.agent_instance_id,
                "preserving shared registry identity because an equivalent live route survives"
            );
        } else {
            remove_routed_registry_identity(state, identity).await;
            registry_retired = true;
        }
    }
    if registry_retired {
        broadcast_ext_to_helpers(
            state,
            crate::session_registry::build_sessions_changed_notification(),
        )
        .await;
    }
    if !state
        .session_to_helper
        .lock()
        .await
        .contains_key(&route_key.session_id)
    {
        retire_unbound_session_state_gate_held(state, &route_key.session_id).await;
    }
}

async fn close_and_retire_owned_session(
    state: &MasterStateInner,
    helper_id: HelperId,
    agent: &AgentCli,
    session_id: &acp::schema::v1::SessionId,
    deadline: tokio::time::Instant,
    retire_on_close_failure: bool,
) -> acp::Result<ReplacedSessionCleanup> {
    let gate = session_lifecycle_gate_for_instance(state, session_id, agent.instance_id).await;
    let _guard = tokio::time::timeout_at(deadline, gate.lock())
        .await
        .map_err(|_| retirement_deadline_error(session_id, "lifecycle_gate"))?;
    {
        let routes = state.session_to_helper.lock().await;
        if !routes
            .get_for_instance(session_id, agent.instance_id)
            .is_some_and(|route| route.helper_id == helper_id)
        {
            return Ok(ReplacedSessionCleanup::NotOwned);
        }
    }

    let cleanup = if !agent_supports_session_close(agent) {
        tracing::warn!(
            target: "master",
            step = "helper→agent",
            op = "close_replaced_session",
            helper_id = ?helper_id,
            old_session_id = %session_id,
            outcome = "unsupported_logical_fallback",
            "agent does not advertise session/close; cancelling best-effort and retiring only WTA state"
        );
        let remaining = retirement_remaining(deadline);
        if remaining.is_zero() {
            return Err(retirement_deadline_error(session_id, "cancel"));
        }
        match tokio::time::timeout(
            remaining,
            agent
                .conn
                .cancel(acp::schema::v1::CancelNotification::new(session_id.clone())),
        )
        .await
        {
            Ok(Ok(())) => {}
            Ok(Err(error)) => {
                tracing::warn!(
                    target: "master",
                    step = "helper→agent",
                    op = "cancel_replaced_session",
                    helper_id = ?helper_id,
                    old_session_id = %session_id,
                    error = %error,
                    "legacy session/cancel fallback failed"
                );
            }
            Err(_) => return Err(retirement_deadline_error(session_id, "cancel")),
        }
        ReplacedSessionCleanup::LogicalFallback
    } else {
        let remaining = retirement_remaining(deadline);
        if remaining.is_zero() {
            return Err(retirement_deadline_error(session_id, "cancel"));
        }
        match tokio::time::timeout(
            remaining,
            agent
                .conn
                .cancel(acp::schema::v1::CancelNotification::new(session_id.clone())),
        )
        .await
        {
            Ok(Ok(())) => {}
            Ok(Err(error)) => {
                tracing::warn!(
                    target: "master",
                    step = "helper→agent",
                    op = "cancel_replaced_session",
                    helper_id = ?helper_id,
                    old_session_id = %session_id,
                    error = %error,
                    "failed to cancel active turn before session/close"
                );
            }
            Err(_) => return Err(retirement_deadline_error(session_id, "cancel")),
        }
        let started = std::time::Instant::now();
        let remaining = retirement_remaining(deadline);
        if remaining.is_zero() {
            return Err(retirement_deadline_error(session_id, "session_close"));
        }
        match tokio::time::timeout(
            remaining,
            agent
                .conn
                .close_session(acp::schema::v1::CloseSessionRequest::new(
                    session_id.clone(),
                )),
        )
        .await
        {
            Ok(Ok(_)) => {
                tracing::info!(
                    target: "master",
                    step = "helper→agent",
                    op = "close_replaced_session",
                    helper_id = ?helper_id,
                    old_session_id = %session_id,
                    outcome = "closed",
                    elapsed_ms = started.elapsed().as_millis() as u64,
                    "physically closed replaced ACP session"
                );
                ReplacedSessionCleanup::PhysicallyClosed
            }
            Ok(Err(error)) => {
                if error.code == acp::ErrorCode::MethodNotFound {
                    tracing::warn!(
                        target: "master",
                        step = "helper→agent",
                        op = "close_replaced_session",
                        helper_id = ?helper_id,
                        old_session_id = %session_id,
                        outcome = "unsupported_logical_fallback",
                        error = %error,
                        "agent advertised session/close but rejected it; retiring only WTA state"
                    );
                    ReplacedSessionCleanup::LogicalFallback
                } else {
                    tracing::error!(
                        target: "master",
                        step = "helper→agent",
                        op = "close_replaced_session",
                        helper_id = ?helper_id,
                        old_session_id = %session_id,
                        outcome = "acp_error",
                        error = %error,
                        elapsed_ms = started.elapsed().as_millis() as u64,
                        "failed to physically close replaced ACP session"
                    );
                    if retire_on_close_failure {
                        ReplacedSessionCleanup::LogicalFallback
                    } else {
                        return Err(error);
                    }
                }
            }
            Err(_) => {
                let message =
                    format!("agent CLI session/close timed out for replaced session {session_id}");
                tracing::error!(
                    target: "master",
                    step = "helper→agent",
                    op = "close_replaced_session",
                    helper_id = ?helper_id,
                    old_session_id = %session_id,
                    outcome = "timeout",
                    timeout_ms = remaining.as_millis() as u64,
                    "timed out physically closing replaced ACP session"
                );
                if retire_on_close_failure {
                    ReplacedSessionCleanup::LogicalFallback
                } else {
                    return Err(
                        acp::Error::new(-32603, message.clone()).data(serde_json::json!({
                            "message": message
                        })),
                    );
                }
            }
        }
    };

    {
        let mut routes = state.session_to_helper.lock().await;
        if !routes
            .get_for_instance(session_id, agent.instance_id)
            .is_some_and(|route| route.helper_id == helper_id)
        {
            unreachable!("session route cannot change while its lifecycle gate is held");
        }
        routes.remove_for_instance(session_id, agent.instance_id);
    }

    let route_key = LiveRouteKey::new(agent.instance_id, session_id.clone());
    let identity = session_identity_for_agent(agent, session_id);
    retire_exact_session_state_gate_held(state, &route_key, Some(&identity)).await;
    Ok(cleanup)
}

fn retirement_deadline_error(session_id: &acp::schema::v1::SessionId, phase: &str) -> acp::Error {
    let message = format!("retirement deadline expired during {phase} for session {session_id}");
    acp::Error::new(-32603, message.clone()).data(serde_json::json!({
        "message": message
    }))
}

async fn retire_unbound_session_state(
    state: &MasterStateInner,
    session_id: &acp::schema::v1::SessionId,
) {
    let gate = session_lifecycle_gate(state, session_id).await;
    let _guard = gate.lock().await;
    if state
        .session_to_helper
        .lock()
        .await
        .contains_key(session_id)
    {
        return;
    }
    retire_unbound_session_state_gate_held(state, session_id).await;
}

async fn retire_unbound_session_state_gate_held(
    state: &MasterStateInner,
    session_id: &acp::schema::v1::SessionId,
) -> bool {
    if state
        .session_to_helper
        .lock()
        .await
        .contains_key(session_id)
    {
        tracing::warn!(
            target: "master_retirement",
            session_id = %session_id,
            "skipping raw ownerless cleanup because a qualified live route remains"
        );
        return false;
    }
    state
        .prompted_agent_pane_sessions
        .lock()
        .await
        .remove(session_id);
    state.pending_usage.lock().await.remove_all(session_id);
    state
        .session_mcp_capabilities
        .remove_all_sessions(session_id)
        .await;
    let identities = state
        .registry
        .snapshot()
        .await
        .into_iter()
        .filter(|row| row.session_id == *session_id && is_live_routed_registry_row(row))
        .map(|row| crate::session_registry::SessionIdentity::from_info(&row))
        .collect::<Vec<_>>();
    let mut registry_changed = false;
    for identity in identities {
        registry_changed |= remove_routed_registry_identity(state, &identity).await;
    }
    if registry_changed {
        broadcast_ext_to_helpers(
            state,
            crate::session_registry::build_sessions_changed_notification(),
        )
        .await;
    }
    true
}

async fn force_retire_owned_session_state(
    state: &MasterStateInner,
    helper_id: HelperId,
    session_id: &acp::schema::v1::SessionId,
) -> ReplacedSessionCleanup {
    let gate = session_lifecycle_gate(state, session_id).await;
    let _guard = gate.lock().await;
    let removed_route = {
        let mut routes = state.session_to_helper.lock().await;
        let agent_instance_id = routes
            .get_for_helper(session_id, helper_id)
            .map(|route| route.agent_instance_id);
        agent_instance_id
            .and_then(|instance_id| routes.remove_for_instance(session_id, instance_id))
    };
    let Some(removed_route) = removed_route else {
        return ReplacedSessionCleanup::NotOwned;
    };
    let agent = {
        let agents = state.agents.lock().await;
        agents
            .values()
            .filter_map(|cell| cell.get())
            .find(|agent| agent.instance_id == removed_route.agent_instance_id)
            .cloned()
    };
    let route_key = LiveRouteKey::new(removed_route.agent_instance_id, session_id.clone());
    let identity = agent
        .as_deref()
        .map(|agent| session_identity_for_agent(agent, session_id));
    retire_exact_session_state_gate_held(state, &route_key, identity.as_ref()).await;
    if identity.is_none()
        && state
            .session_to_helper
            .lock()
            .await
            .contains_key(session_id)
    {
        tracing::warn!(
            target: "master_retirement",
            session_id = %session_id,
            agent_instance_id = %removed_route.agent_instance_id,
            "retired an exact route without registry provenance; preserving colliding live registry rows"
        );
    }
    ReplacedSessionCleanup::LogicalFallback
}

fn agent_supports_session_close(agent: &AgentCli) -> bool {
    agent
        .cached_init_resp
        .agent_capabilities
        .session_capabilities
        .close
        .is_some()
}

async fn handle_close_tab_session(
    state: &Arc<MasterStateInner>,
    params: &crate::session_registry::CloseTabSessionParams,
    reset_only: bool,
) -> acp::Result<acp::schema::v1::ExtResponse> {
    let deadline = tokio::time::Instant::now() + SESSION_CLOSE_TIMEOUT;
    retire_tab_session(state, params, reset_only, false, deadline).await?;
    let raw = serde_json::value::RawValue::from_string("{}".to_string())
        .expect("empty object is valid JSON");
    Ok(acp::schema::v1::ExtResponse::new(raw.into()))
}

async fn retire_tab_session(
    state: &Arc<MasterStateInner>,
    params: &crate::session_registry::CloseTabSessionParams,
    reset_only: bool,
    destructive: bool,
    deadline: tokio::time::Instant,
) -> acp::Result<ReplacedSessionCleanup> {
    let (tab_id, target, newly_marked_close, deferred_pending) = {
        let _ownership_guard = state.tab_ownership_gate.lock().await;
        let rekeys = state.tab_retirement_rekeys.lock().await;
        let tab_id = resolve_tab_retirement_id(&rekeys, &params.tab_id);
        drop(rekeys);
        let mut target = {
            let meta = state.helper_meta.lock().await;
            meta.iter().find_map(|(helper_id, recovery)| {
                (recovery.owner_tab_id.as_deref() == Some(tab_id.as_str()))
                    .then(|| (*helper_id, recovery.last_session_id.clone()))
            })
        };
        if target.is_none() {
            target = state.pending_session_helpers.lock().await.iter().find_map(
                |(helper_id, owner_tab_id)| {
                    (owner_tab_id.as_deref() == Some(tab_id.as_str())).then_some((*helper_id, None))
                },
            );
        }
        let newly_marked_close = if let Some((owner_helper_id, _)) = &target {
            state
                .closing_session_helpers
                .lock()
                .await
                .insert(*owner_helper_id)
        } else {
            false
        };
        let deferred_pending = if let Some((owner_helper_id, _)) = &target {
            state
                .pending_session_helpers
                .lock()
                .await
                .contains_key(owner_helper_id)
        } else {
            false
        };
        (tab_id, target, newly_marked_close, deferred_pending)
    };
    let matched_helper_id = target.as_ref().map(|(helper_id, _)| *helper_id);

    let live_target = match target {
        Some((owner_helper_id, Some(session_id))) => {
            let agent_instance_id = {
                let routes = state.session_to_helper.lock().await;
                routes
                    .get_for_helper(&session_id, owner_helper_id)
                    .map(|route| route.agent_instance_id)
            };
            agent_instance_id
                .map(|agent_instance_id| (owner_helper_id, session_id, agent_instance_id))
        }
        Some((owner_helper_id, None)) => {
            let route = {
                let routes = state.session_to_helper.lock().await;
                let found = routes.iter().find_map(|(session_id, route)| {
                    (route.helper_id == owner_helper_id)
                        .then_some((session_id.clone(), route.agent_instance_id))
                });
                found
            };
            route.map(|(session_id, agent_instance_id)| {
                (owner_helper_id, session_id, agent_instance_id)
            })
        }
        None => None,
    };

    let Some((owner_helper_id, session_id, agent_instance_id)) = live_target else {
        let orphan = { state.orphaned_tabs.lock().await.get(&tab_id).cloned() };
        if let Some((agent_key, orphan_helper_id, orphan_session_id)) = orphan {
            let gate = session_lifecycle_gate(state, &orphan_session_id).await;
            let _guard = match tokio::time::timeout_at(deadline, gate.lock()).await {
                Ok(guard) => guard,
                Err(_) if destructive => {
                    tracing::error!(
                        target: "master_retirement",
                        tab_id,
                        helper_id = ?orphan_helper_id,
                        session_id = %orphan_session_id,
                        "retirement deadline expired waiting for orphan lifecycle gate; deferring exact orphan cleanup"
                    );
                    schedule_deferred_tab_orphan_cleanup(
                        state,
                        agent_key,
                        orphan_helper_id,
                        orphan_session_id,
                    );
                    return Ok(ReplacedSessionCleanup::LogicalFallback);
                }
                Err(_) => {
                    return Err(retirement_deadline_error(
                        &orphan_session_id,
                        "lifecycle_gate",
                    ));
                }
            };
            let orphan_is_current =
                state
                    .orphaned_tabs
                    .lock()
                    .await
                    .get(&tab_id)
                    .is_some_and(|current| {
                        current
                            == &(
                                agent_key.clone(),
                                orphan_helper_id,
                                orphan_session_id.clone(),
                            )
                    });
            if !orphan_is_current {
                return Ok(ReplacedSessionCleanup::NotOwned);
            }
            if state
                .session_to_helper
                .lock()
                .await
                .contains_key(&orphan_session_id)
            {
                state.orphaned_tabs.lock().await.remove(&tab_id);
                return Ok(ReplacedSessionCleanup::NotOwned);
            }
            let agent = {
                let agents = state.agents.lock().await;
                agents.get(&agent_key).and_then(|cell| cell.get()).cloned()
            };
            let orphan_agent_instance_id = agent.as_ref().map(|agent| agent.instance_id);
            let orphan_identity = agent
                .as_deref()
                .map(|agent| session_identity_for_agent(agent, &orphan_session_id));

            let cleanup = if let Some(agent) = agent {
                let cancel = tokio::time::timeout_at(
                    deadline,
                    agent.conn.cancel(acp::schema::v1::CancelNotification::new(
                        orphan_session_id.clone(),
                    )),
                )
                .await;
                let cancel_timed_out = match cancel {
                    Ok(Ok(())) => false,
                    Ok(Err(error)) => {
                        tracing::warn!(
                            target: "master",
                            tab_id,
                            session_id = %orphan_session_id,
                            error = %error,
                                "failed to cancel orphaned turn before retirement"
                        );
                        false
                    }
                    Err(_) if destructive => {
                        tracing::error!(
                            target: "master_retirement",
                            tab_id,
                            session_id = %orphan_session_id,
                            "retirement deadline expired cancelling orphaned turn; retiring WTA state"
                        );
                        true
                    }
                    Err(_) => {
                        return Err(retirement_deadline_error(&orphan_session_id, "cancel"));
                    }
                };
                if cancel_timed_out {
                    ReplacedSessionCleanup::LogicalFallback
                } else if agent_supports_session_close(&agent) {
                    match tokio::time::timeout_at(
                        deadline,
                        agent
                            .conn
                            .close_session(acp::schema::v1::CloseSessionRequest::new(
                                orphan_session_id.clone(),
                            )),
                    )
                    .await
                    {
                        Ok(Ok(_)) => ReplacedSessionCleanup::PhysicallyClosed,
                        Ok(Err(error)) if error.code == acp::ErrorCode::MethodNotFound => {
                            tracing::warn!(
                                target: "master",
                                tab_id,
                                session_id = %orphan_session_id,
                                error = %error,
                                "agent advertised session/close but rejected it; retiring orphaned WTA state"
                            );
                            ReplacedSessionCleanup::LogicalFallback
                        }
                        Ok(Err(error)) if destructive => {
                            tracing::error!(
                                target: "master",
                                tab_id,
                                session_id = %orphan_session_id,
                                error = %error,
                                "failed to physically close orphan; retiring WTA state"
                            );
                            ReplacedSessionCleanup::LogicalFallback
                        }
                        Ok(Err(error)) => return Err(error),
                        Err(_) if destructive => {
                            tracing::error!(
                                target: "master",
                                tab_id,
                                session_id = %orphan_session_id,
                                "session/close timed out for orphan; retiring WTA state"
                            );
                            ReplacedSessionCleanup::LogicalFallback
                        }
                        Err(_) => {
                            return Err(acp::Error::internal_error().data(serde_json::json!({
                                "message": format!(
                                    "session/close timed out for orphaned tab {}",
                                    tab_id
                                )
                            })));
                        }
                    }
                } else {
                    ReplacedSessionCleanup::LogicalFallback
                }
            } else if destructive {
                tracing::warn!(
                    target: "master",
                    tab_id,
                    session_id = %orphan_session_id,
                    "orphan agent is unavailable; retiring WTA state"
                );
                ReplacedSessionCleanup::LogicalFallback
            } else {
                return Err(acp::Error::internal_error().data(serde_json::json!({
                    "message": format!(
                        "agent for orphaned tab {} is no longer available",
                        tab_id
                    )
                })));
            };

            {
                let mut orphaned_sessions = state.orphaned_sessions.lock().await;
                if let Some(sessions) = orphaned_sessions.get_mut(&agent_key) {
                    sessions.remove(&orphan_session_id);
                    if sessions.is_empty() {
                        orphaned_sessions.remove(&agent_key);
                    }
                }
            }
            state.orphaned_tabs.lock().await.remove(&tab_id);
            if let Some(agent_instance_id) = orphan_agent_instance_id {
                retire_exact_session_state_gate_held(
                    state,
                    &LiveRouteKey::new(agent_instance_id, orphan_session_id.clone()),
                    orphan_identity.as_ref(),
                )
                .await;
            } else {
                retire_unbound_session_state_gate_held(state, &orphan_session_id).await;
            }
            state.helper_meta.lock().await.remove(&orphan_helper_id);
            state
                .pending_session_helpers
                .lock()
                .await
                .remove(&orphan_helper_id);
            tracing::info!(
                target: "master",
                tab_id,
                helper_id = ?orphan_helper_id,
                session_id = %orphan_session_id,
                cleanup = ?cleanup,
                "closed ACP session resolved from destroyed tab"
            );
            return Ok(cleanup);
        }

        if !destructive && !deferred_pending && newly_marked_close {
            if let Some(helper_id) = matched_helper_id {
                state.helper_meta.lock().await.remove(&helper_id);
                state
                    .closing_session_helpers
                    .lock()
                    .await
                    .remove(&helper_id);
            }
        }
        tracing::debug!(
            target: "master",
            tab_id,
            deferred = deferred_pending,
            "close-by-tab found no live session; treating duplicate, late, or in-flight request as success"
        );
        return Ok(ReplacedSessionCleanup::NotOwned);
    };

    let agent = {
        let agents = state.agents.lock().await;
        agents
            .values()
            .filter_map(|cell| cell.get())
            .find(|agent| agent.instance_id == agent_instance_id)
            .cloned()
    };

    let cleanup = if let Some(agent) = agent {
        close_and_retire_owned_session(
            state,
            owner_helper_id,
            &agent,
            &session_id,
            deadline,
            destructive,
        )
        .await?
    } else if destructive {
        tracing::warn!(
            target: "master",
            tab_id,
            helper_id = ?owner_helper_id,
            session_id = %session_id,
            agent_instance_id = %agent_instance_id,
            "owning agent is unavailable; retiring WTA state"
        );
        force_retire_owned_session_state(state, owner_helper_id, &session_id).await
    } else {
        return Err(acp::Error::internal_error().data(serde_json::json!({
            "message": format!(
                "agent instance {} for tab {} is no longer available",
                agent_instance_id, tab_id
            )
        })));
    };
    if cleanup != ReplacedSessionCleanup::NotOwned {
        // This is intentional tab destruction, not a helper crash. Remove the
        // recovery record only when the transaction consumes the closing
        // marker or the helper disconnects. Keeping the marker here closes the
        // race where a committing transaction has just removed its pending
        // flag but has not yet checked whether tab close retired its session.
        state.orphaned_tabs.lock().await.remove(&tab_id);
        if reset_only && !deferred_pending {
            state
                .closing_session_helpers
                .lock()
                .await
                .remove(&owner_helper_id);
            if let Some(meta) = state.helper_meta.lock().await.get_mut(&owner_helper_id) {
                meta.last_session_id = None;
            }
        }
        if destructive {
            state.orphaned_tabs.lock().await.remove(&tab_id);
            {
                let mut orphaned_sessions = state.orphaned_sessions.lock().await;
                for sessions in orphaned_sessions.values_mut() {
                    sessions.remove(&session_id);
                }
                orphaned_sessions.retain(|_, sessions| !sessions.is_empty());
            }
            if !deferred_pending {
                state.helper_meta.lock().await.remove(&owner_helper_id);
                state
                    .pending_session_helpers
                    .lock()
                    .await
                    .remove(&owner_helper_id);
                state.session_transaction_changed.notify_waiters();
            }
        }
    }
    tracing::info!(
        target: "master",
        tab_id,
        helper_id = ?owner_helper_id,
        session_id = %session_id,
        cleanup = ?cleanup,
        "closed ACP session resolved from destroyed tab"
    );

    Ok(cleanup)
}

/// Canonical key for the agent-CLI pool: authoritative agent identity,
/// execution source, and full command line. Two tabs with the same identity,
/// source, and command share one CLI; custom and built-in agents never share
/// merely because their commands happen to match.
fn agent_cmd_key(
    command: &str,
    agent_id: Option<&str>,
    source: &crate::agent_source::AgentSource,
) -> AgentCmdKey {
    agent_cmd_key_with_provider(command, agent_id, source, &ProviderBinding::Native)
}

fn agent_cmd_key_with_provider(
    command: &str,
    agent_id: Option<&str>,
    source: &crate::agent_source::AgentSource,
    provider_binding: &ProviderBinding,
) -> AgentCmdKey {
    crate::agent_lifecycle::agent_key(
        command,
        agent_id,
        source,
        &provider_binding.pool_key(),
        provider_binding.is_model_scoped(),
    )
}

fn agent_admission_key_with_provider(
    command: &str,
    agent_id: Option<&str>,
    source: &crate::agent_source::AgentSource,
    provider_binding: &ProviderBinding,
) -> String {
    crate::agent_lifecycle::agent_key(
        command,
        agent_id,
        source,
        &provider_binding.admission_binding_key(),
        provider_binding.is_model_scoped(),
    )
}

#[derive(Default)]
struct CustomAcpCatalog {
    known: bool,
    epoch: u64,
    bindings: HashMap<String, CustomAcpBinding>,
    discovery_commands: HashMap<String, String>,
    unknown_cancelled: tokio_util::sync::CancellationToken,
    inventories: HashMap<String, HashSet<String>>,
}

struct CustomAcpBinding {
    command: String,
    epoch: u64,
    cancelled: tokio_util::sync::CancellationToken,
    needs_complete_inventory: bool,
}

impl CustomAcpCatalog {
    fn permit(
        &self,
        agent: &AgentCli,
        state: &MasterStateInner,
    ) -> Option<(u64, tokio_util::sync::CancellationToken)> {
        self.permit_for(
            &agent.resolved_agent_id,
            &agent.source,
            &agent.cmd_key,
            &agent.history_refresh,
            state,
        )
    }

    fn permit_for(
        &self,
        resolved_agent_id: &str,
        source: &crate::agent_source::AgentSource,
        cmd_key: &str,
        history_refresh: &AgentHistoryRefresh,
        state: &MasterStateInner,
    ) -> Option<(u64, tokio_util::sync::CancellationToken)> {
        if !uses_custom_acp_catalog_for(resolved_agent_id, source)
            || history_refresh
                .retired
                .load(std::sync::atomic::Ordering::Acquire)
        {
            return None;
        }
        if !self.known {
            return (state
                .default_agent_id
                .as_deref()
                .is_some_and(|id| id.eq_ignore_ascii_case(resolved_agent_id))
                && matches_history_command_for(
                    resolved_agent_id,
                    source,
                    cmd_key,
                    history_refresh,
                    &state.default_agent_cmd,
                ))
            .then(|| (0, self.unknown_cancelled.clone()));
        }
        let binding = self.bindings.get(&resolved_agent_id.to_ascii_lowercase())?;
        let matches = matches_history_command_for(
            resolved_agent_id,
            source,
            cmd_key,
            history_refresh,
            &binding.command,
        );
        matches.then(|| (binding.epoch, binding.cancelled.clone()))
    }

    fn commands(&self) -> HashMap<String, String> {
        self.discovery_commands.clone()
    }

    #[cfg(test)]
    fn is_empty(&self) -> bool {
        self.discovery_commands.is_empty()
    }
}

fn matches_history_command_for(
    resolved_agent_id: &str,
    source: &crate::agent_source::AgentSource,
    cmd_key: &str,
    history_refresh: &AgentHistoryRefresh,
    command: &str,
) -> bool {
    cmd_key == agent_cmd_key(command, Some(resolved_agent_id), source)
        && history_refresh
            .target
            .get()
            .is_none_or(|target| target.command == command)
}

fn uses_custom_acp_catalog(agent: &AgentCli) -> bool {
    uses_custom_acp_catalog_for(&agent.resolved_agent_id, &agent.source)
}

fn uses_custom_acp_catalog_for(
    resolved_agent_id: &str,
    source: &crate::agent_source::AgentSource,
) -> bool {
    resolved_agent_id.starts_with("custom:") && *source == crate::agent_source::AgentSource::Host
}

struct AgentHistoryRefresh {
    gate: Arc<Mutex<HistoryRefreshState>>,
    mutation_gate: Mutex<()>,
    generation: std::sync::atomic::AtomicU64,
    retired: std::sync::atomic::AtomicBool,
    supports_list: std::sync::atomic::AtomicBool,
    refresh_requested: std::sync::atomic::AtomicBool,
    failure: Mutex<Option<HistoryRefreshFailure>>,
    target: OnceLock<history::HistoryTarget>,
    cancelled: tokio_util::sync::CancellationToken,
    worker_started: std::sync::atomic::AtomicBool,
    retry_requested: tokio::sync::Notify,
}

impl Default for AgentHistoryRefresh {
    fn default() -> Self {
        Self {
            gate: Arc::default(),
            mutation_gate: Mutex::default(),
            generation: std::sync::atomic::AtomicU64::default(),
            retired: std::sync::atomic::AtomicBool::default(),
            supports_list: std::sync::atomic::AtomicBool::new(true),
            refresh_requested: std::sync::atomic::AtomicBool::new(false),
            failure: Mutex::default(),
            target: OnceLock::default(),
            cancelled: tokio_util::sync::CancellationToken::default(),
            worker_started: std::sync::atomic::AtomicBool::default(),
            retry_requested: tokio::sync::Notify::default(),
        }
    }
}

/// Lightweight history discovery source owned independently of resident
/// interactive chat `AgentCli` processes.
struct HistorySource {
    source_id: AgentInstanceId,
    cmd_key: AgentCmdKey,
    resolved_agent_id: String,
    cli_source: Option<crate::agent_sessions::CliSource>,
    source: crate::agent_source::AgentSource,
    history_refresh: AgentHistoryRefresh,
    listed_ever: Mutex<HashSet<String>>,
}

struct HistorySubject<'a> {
    owner_id: AgentInstanceId,
    cmd_key: &'a str,
    resolved_agent_id: &'a str,
    cli_source: Option<&'a crate::agent_sessions::CliSource>,
    source: &'a crate::agent_source::AgentSource,
    history_refresh: &'a AgentHistoryRefresh,
    listed_ever: &'a Mutex<HashSet<String>>,
    pooled_agent_info: Option<&'a acp::schema::v1::Implementation>,
    supports_list_capability: bool,
}

impl AgentCli {
    fn history_subject(&self) -> HistorySubject<'_> {
        HistorySubject {
            owner_id: self.instance_id,
            cmd_key: &self.cmd_key,
            resolved_agent_id: &self.resolved_agent_id,
            cli_source: self.cli_source.as_ref(),
            source: &self.source,
            history_refresh: &self.history_refresh,
            listed_ever: &self.listed_ever,
            pooled_agent_info: self.cached_init_resp.agent_info.as_ref(),
            supports_list_capability: self
                .cached_init_resp
                .agent_capabilities
                .session_capabilities
                .list
                .is_some(),
        }
    }
}

impl HistorySource {
    fn history_subject(&self) -> HistorySubject<'_> {
        HistorySubject {
            owner_id: self.source_id,
            cmd_key: &self.cmd_key,
            resolved_agent_id: &self.resolved_agent_id,
            cli_source: self.cli_source.as_ref(),
            source: &self.source,
            history_refresh: &self.history_refresh,
            listed_ever: &self.listed_ever,
            pooled_agent_info: None,
            supports_list_capability: self
                .history_refresh
                .supports_list
                .load(std::sync::atomic::Ordering::Acquire),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HistoryRefreshFailure {
    Timeout,
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct HistorySyncStatus {
    status: crate::session_registry::HistoryLoadStatus,
    error_kind: Option<crate::session_registry::HistoryErrorKind>,
}

impl From<crate::session_registry::HistoryLoadStatus> for HistorySyncStatus {
    fn from(status: crate::session_registry::HistoryLoadStatus) -> Self {
        Self {
            status,
            error_kind: None,
        }
    }
}

#[derive(Default)]
struct HistoryRefreshState {
    catalog_epoch: Option<u64>,
    next_refresh_at: Option<tokio::time::Instant>,
    failures: u32,
    startup_exhausted: bool,
    retry_epoch: u64,
    last_count: Option<usize>,
    query: history::HistoryQuery,
    listing_started_at_ms: Option<u64>,
    owner: Option<AgentInstanceId>,
    cwd_baseline: Option<HashMap<crate::session_registry::SessionIdentity, u64>>,
}

impl HistoryRefreshState {
    fn retry_paused_history(&mut self) -> bool {
        if !self.query.retry_paused() {
            return false;
        }
        self.failures = 0;
        self.next_refresh_at = None;
        true
    }

    fn observe_retry_epoch(&mut self, epoch: u64) {
        if epoch > self.retry_epoch {
            self.retry_epoch = epoch;
            self.startup_exhausted = false;
            self.failures = 0;
            self.next_refresh_at = None;
        }
    }

    fn record_failure(&mut self) -> std::time::Duration {
        self.failures = self.failures.saturating_add(1).min(5);
        std::time::Duration::from_secs((5u64 << (self.failures - 1)).min(60))
    }

    fn retry_due(&self) -> bool {
        !self.startup_exhausted
            && self
                .next_refresh_at
                .is_none_or(|at| at <= tokio::time::Instant::now())
    }
}

/// One spawned agent CLI subprocess and everything a helper needs to
/// talk to it. Shared (`Arc`) across every helper currently bound to
/// this agent.
struct AgentCli {
    instance_id: AgentInstanceId,
    resolved_agent_id: String,
    /// Master is the ACP *client* of this CLI. Every helper request for
    /// a session owned by this agent forwards onto this connection.
    conn: conn::ClientLink,
    /// This CLI's `initialize` response, replayed verbatim to every
    /// helper that binds to it (re-forwarding `initialize` to the CLI
    /// returns empty `agent_info` on most backends, which blanks the
    /// XAML agent bar). Per-agent so each tab's bar shows ITS agent.
    cached_init_resp: acp::schema::v1::InitializeResponse,
    /// The CLI provider, resolved from this agent's id/command line.
    /// Stamped on every SessionInfo this agent's sessions upsert so the
    /// F2 view labels each row with its real CLI (Gemini vs Claude),
    /// not one process-wide value.
    cli_source: Option<crate::agent_sessions::CliSource>,
    history_refresh: AgentHistoryRefresh,
    /// Session ids THIS agent's `session/list` has returned at least once.
    ///
    /// Reconcile may only drop rows from this set. `cli_source` does not
    /// identify a session universe: host Copilot, Copilot in WSL Debian, and
    /// Copilot in WSL Ubuntu all stamp `Some(Copilot)` yet list disjoint
    /// sessions. Keying the prune on "ids I previously listed and no longer
    /// list" is what stops two such agents from deleting each other's rows on
    /// every 5 s poll — which otherwise thrashes forever, since each one
    /// re-adds what the other just dropped.
    listed_ever: Mutex<HashSet<String>>,
    source: crate::agent_source::AgentSource,
    /// The pool key (agent command line) this CLI was spawned under —
    /// the same `AgentCmdKey` used in [`MasterStateInner::agents`]. Lets
    /// helper-disconnect cleanup and `load_session` scope orphan tracking
    /// to THIS agent (and this exact instance, via `Arc::ptr_eq`), so a
    /// crashed-and-respawned CLI under the same command line never inherits
    /// another instance's stale orphan sessions.
    cmd_key: AgentCmdKey,
    /// Native Host cloud catalog retained independently from the BYOK session's
    /// own ACP selector. A clean discovery probe may still be pending after the
    /// real CLI has initialized; helpers receive the eventual result through a
    /// private WTA notification.
    cloud_catalog: Mutex<NativeCloudCatalogState>,
    /// Helpers currently bound to this exact CLI instance. Used to target the
    /// eventual clean-probe result without leaking one agent/source catalog to
    /// unrelated helpers in the same master.
    bound_helpers: Mutex<HashSet<HelperId>>,
}

struct AgentAuthenticationBridge {
    gate: Mutex<()>,
    stderr: AgentStderrLog,
}

type AuthenticationResult = acp::Result<acp::schema::v1::AuthenticateResponse>;
type PrivateAuthSubscriber = mpsc::UnboundedSender<acp::schema::v1::ExtNotification>;

async fn auth_subscriber_closed(subscriber: &Option<PrivateAuthSubscriber>) {
    if let Some(subscriber) = subscriber {
        subscriber.closed().await;
    } else {
        futures::future::pending::<()>().await;
    }
}

async fn forward_shared_authentication(
    bridge: Arc<AgentAuthenticationBridge>,
    attempt_id: Option<uuid::Uuid>,
    subscriber: Option<PrivateAuthSubscriber>,
    request: impl Future<Output = AuthenticationResult>,
    mut response: tokio::sync::oneshot::Sender<AuthenticationResult>,
) {
    let result = tokio::time::timeout(AUTH_TIMEOUT, async {
        let _guard = tokio::select! {
            biased;
            _ = auth_subscriber_closed(&subscriber) =>
                return Err(acp::Error::internal_error().data("authentication helper disconnected")),
            _ = response.closed() =>
                return Err(acp::Error::internal_error().data("authentication request cancelled")),
            guard = bridge.gate.lock() => guard,
        };
        let (mut progress_guard, mut progress) = if attempt_id.is_some() {
            let (guard, receiver) = bridge.stderr.subscribe_auth_browser();
            (Some(guard), Some(receiver))
        } else {
            (None, None)
        };
        tokio::pin!(request);
        let mut sent_browser = false;
        loop {
            tokio::select! {
                biased;
                result = &mut request => return result,
                _ = auth_subscriber_closed(&subscriber) => {
                    drop(progress_guard.take());
                    drop(progress.take());
                    // Standard ACP has no authenticate cancellation. Keep the
                    // same process serialized until its reply or the deadline,
                    // but immediately retire the disconnected owner's progress.
                    return request.await;
                }
                _ = response.closed() => {
                    drop(progress_guard.take());
                    drop(progress.take());
                    return request.await;
                }
                Some(url) = async {
                    match &mut progress {
                        Some(receiver) => receiver.recv().await,
                        None => futures::future::pending().await,
                    }
                }, if !sent_browser && progress.is_some() => {
                    if let (Some(attempt_id), Some(subscriber)) = (attempt_id, &subscriber) {
                        let notification = browser_notification(attempt_id, &url)?;
                        if subscriber.send(notification).is_err() {
                            drop(progress_guard.take());
                            drop(progress.take());
                            return request.await;
                        }
                        sent_browser = true;
                    }
                }
            }
        }
    })
    .await
    .unwrap_or_else(|_| {
        Err(acp::Error::internal_error().data("authentication timed out after 300 seconds"))
    });
    // The requesting pipe may already have gone away.
    let _ = response.send(result);
}

fn update_model_switch_channel_from_load(
    session_id: &acp::schema::v1::SessionId,
    response: &acp::schema::v1::LoadSessionResponse,
) -> (Vec<crate::app::AcpModelInfo>, Option<String>) {
    crate::protocol::acp::model_select::models_from_load_session(session_id.0.as_ref(), response)
}

#[derive(Clone, Debug)]
struct NativeCloudCatalog {
    models: Vec<crate::app::AcpModelInfo>,
    source: CloudCatalogSource,
}

#[derive(Debug, Default)]
enum NativeCloudCatalogState {
    #[default]
    Unavailable,
    Pending,
    Ready(NativeCloudCatalog),
    Failed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CloudCatalogSource {
    Helper,
    CleanProbe,
}

impl CloudCatalogSource {
    fn as_str(self) -> &'static str {
        match self {
            Self::Helper => "helper",
            Self::CleanProbe => "clean_probe",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CloudCatalogPlan {
    None,
    Supplied,
    CleanProbe,
}

fn cloud_catalog_plan(
    source: &crate::agent_source::AgentSource,
    byok_mode: crate::agent_registry::ByokMode,
    shared_provider_complete: bool,
    supplied_models_empty: bool,
) -> CloudCatalogPlan {
    if !matches!(source, crate::agent_source::AgentSource::Host) {
        return CloudCatalogPlan::None;
    }
    if !supplied_models_empty {
        return CloudCatalogPlan::Supplied;
    }
    if shared_provider_complete && byok_mode != crate::agent_registry::ByokMode::Unsupported {
        return CloudCatalogPlan::CleanProbe;
    }
    CloudCatalogPlan::None
}

fn prepare_native_cloud_catalog(
    resolved_agent_id: &str,
    source: &crate::agent_source::AgentSource,
    provider_binding: &ProviderBinding,
    supplied_models: Vec<crate::app::AcpModelInfo>,
) -> (NativeCloudCatalogState, bool) {
    let profile = crate::agent_registry::lookup_profile_by_id(resolved_agent_id);
    match cloud_catalog_plan(
        source,
        profile.byok_mode,
        provider_binding.has_active_custom_provider(),
        supplied_models.is_empty(),
    ) {
        CloudCatalogPlan::None => (NativeCloudCatalogState::Unavailable, false),
        CloudCatalogPlan::Supplied => (
            NativeCloudCatalogState::Ready(NativeCloudCatalog {
                models: supplied_models,
                source: CloudCatalogSource::Helper,
            }),
            false,
        ),
        CloudCatalogPlan::CleanProbe => (NativeCloudCatalogState::Pending, true),
    }
}

async fn add_ready_cloud_catalog(
    agent: &AgentCli,
    wta_meta: &mut crate::session_registry::WtaMeta,
) -> Result<(), serde_json::Error> {
    let catalog = agent.cloud_catalog.lock().await;
    let NativeCloudCatalogState::Ready(catalog) = &*catalog else {
        return Ok(());
    };
    wta_meta.cloud_models = Some(serde_json::to_string(&catalog.models)?);
    wta_meta.cloud_models_source = Some(catalog.source.as_str().to_string());
    Ok(())
}

async fn initialize_response_for_agent(
    agent: &AgentCli,
    session_mcp_available: bool,
) -> Result<acp::schema::v1::InitializeResponse, serde_json::Error> {
    let mut response = agent.cached_init_resp.clone();
    let binding = crate::session_registry::extract_wta_meta(&mut response.meta);
    let mut wta_meta = crate::session_registry::WtaMeta {
        resolved_agent_id: Some(agent.resolved_agent_id.clone()),
        resolved_model_source: binding.resolved_model_source,
        proposal_mcp: session_mcp_available.then(|| "http-v1".to_string()),
        ..Default::default()
    };
    add_ready_cloud_catalog(agent, &mut wta_meta).await?;
    crate::session_registry::inject_wta_meta(&mut response.meta, &wta_meta);
    Ok(response)
}

async fn notify_bound_helpers(
    state: &MasterStateInner,
    agent: &AgentCli,
    notification: acp::schema::v1::ExtNotification,
) {
    let helper_ids: Vec<_> = agent.bound_helpers.lock().await.iter().copied().collect();
    let mut subscribers = state.helper_ext_subscribers.lock().await;
    for helper_id in helper_ids {
        let Some(tx) = subscribers.get(&helper_id) else {
            continue;
        };
        if let Err(error) = tx.send(notification.clone()) {
            tracing::warn!(
                target: "master",
                helper_id = ?helper_id,
                method = %notification.method,
                %error,
                "cloud catalog notification channel closed; pruning subscriber"
            );
            subscribers.remove(&helper_id);
        }
    }
}

fn start_clean_cloud_catalog_probe<F>(
    state: Arc<MasterStateInner>,
    agent: Arc<AgentCli>,
    resolved_agent_id: String,
    probe: F,
) where
    F: Future<Output = Result<crate::protocol::acp::probe::ProbeResult>> + 'static,
{
    tokio::task::spawn_local(async move {
        match probe.await {
            Ok(result) => {
                let catalog = NativeCloudCatalog {
                    models: result.available_models,
                    source: CloudCatalogSource::CleanProbe,
                };
                tracing::info!(
                    target: "master",
                    agent_id = %resolved_agent_id,
                    model_count = catalog.models.len(),
                    "clean native cloud model probe completed for BYOK agent"
                );
                {
                    let mut state = agent.cloud_catalog.lock().await;
                    *state = NativeCloudCatalogState::Ready(catalog.clone());
                }
                if !catalog.models.is_empty() {
                    notify_bound_helpers(
                        &state,
                        &agent,
                        crate::protocol::acp::model_select::build_wta_cloud_catalog_notification(
                            &catalog.models,
                            catalog.source.as_str(),
                        ),
                    )
                    .await;
                }
            }
            Err(error) => {
                {
                    let mut state = agent.cloud_catalog.lock().await;
                    *state = NativeCloudCatalogState::Failed;
                }
                tracing::warn!(
                    target: "master",
                    agent_id = %resolved_agent_id,
                    %error,
                    "clean native cloud model probe failed; Host helper will continue with host cache and agent-advertised models"
                );
            }
        }
    });
}

/// Per-helper ownership metadata stashed in
/// [`MasterStateInner::helper_meta`]. See the field doc for lifecycle.
#[derive(Debug, Clone, Default)]
pub(crate) struct HelperRecoveryMeta {
    /// The WT tab StableId that owns this helper's agent pane, from
    /// `_meta.wta.owner_tab_id`. `None` for non-agent-pane helpers.
    pub(crate) owner_tab_id: Option<String>,
    /// The most recently created or loaded session for this helper.
    pub(crate) last_session_id: Option<acp::schema::v1::SessionId>,
}

/// Master's `acp::Client` impl: handles inbound from the agent CLI.
///
/// `session_notification` fans out to the owning helper via its
/// notification channel. The request-shaped Client methods
/// (`request_permission`, `create_terminal`, `terminal_*`,
/// `read_text_file`, `write_text_file`) look up the owning helper by
/// `args.session_id` in `session_to_helper` and forward the call on
/// that helper's `AgentSideConnection` — the helper's `WtaClient`
/// then runs the same handler it ran pre-helper-split (TUI permission
/// UI, `ShellManager`, etc.). The agent CLI sees the helper's
/// response as if master had answered directly.
#[derive(Clone)]
struct MasterClient {
    state: Arc<MasterStateInner>,
    agent_instance_id: Option<AgentInstanceId>,
}

impl MasterClient {
    fn route_entry_from_table<'a>(
        &self,
        routes: &'a LiveRouteTable,
        sid: &acp::schema::v1::SessionId,
    ) -> Option<(LiveRouteKey, &'a HelperRoute)> {
        match self.agent_instance_id {
            Some(instance_id) => {
                let key = LiveRouteKey::new(instance_id, sid.clone());
                routes.routes.get(&key).map(|route| (key, route))
            }
            None => {
                let mut matches = routes
                    .iter_qualified()
                    .filter(|(key, _)| &key.session_id == sid)
                    .map(|(key, route)| (key.clone(), route));
                let route = matches.next()?;
                matches.next().is_none().then_some(route)
            }
        }
    }

    fn route_from_table<'a>(
        &self,
        routes: &'a LiveRouteTable,
        session_id: &acp::schema::v1::SessionId,
    ) -> Option<&'a HelperRoute> {
        match self.agent_instance_id {
            Some(instance_id) => routes.get_for_instance(session_id, instance_id),
            None => routes.get(session_id),
        }
    }

    /// Look up the helper owning `sid` and clone the forwarder + id.
    ///
    /// Returns `Err(internal_error)` if either (a) no helper is bound
    /// to this session — typically means the agent CLI emitted a
    /// stale request after the owning helper disconnected — or
    /// (b) the routing entry has no forwarder (production code never
    /// reaches this branch; see `HelperRoute::forwarder`).
    async fn route_for(
        &self,
        sid: &acp::schema::v1::SessionId,
        op: &'static str,
    ) -> acp::Result<(HelperId, conn::AgentLink)> {
        self.route_for_with_key(sid, op)
            .await
            .map(|(_, helper_id, forwarder)| (helper_id, forwarder))
    }

    async fn route_for_with_key(
        &self,
        sid: &acp::schema::v1::SessionId,
        op: &'static str,
    ) -> acp::Result<(LiveRouteKey, HelperId, conn::AgentLink)> {
        let entry = {
            let map = self.state.session_to_helper.lock().await;
            self.route_entry_from_table(&map, sid)
                .map(|(key, route)| (key, route.clone()))
        };
        match entry {
            Some((
                route_key,
                HelperRoute {
                    helper_id,
                    forwarder: Some(forwarder),
                    ..
                },
            )) => Ok((route_key, helper_id, forwarder)),
            Some((
                _,
                HelperRoute {
                    forwarder: None,
                    helper_id,
                    ..
                },
            )) => {
                tracing::error!(
                    target: "master",
                    op = op,
                    session_id = ?sid,
                    helper_id = ?helper_id,
                    "routing entry has no forwarder — bug; routing entry should always carry the helper's AgentSideConnection",
                );
                Err(acp::Error::internal_error()
                    .data(serde_json::json!("master routing entry missing forwarder")))
            }
            None => {
                tracing::warn!(
                    target: "master",
                    op = op,
                    session_id = ?sid,
                    "agent CLI sent request for unknown SessionId — no helper to route to",
                );
                Err(acp::Error::internal_error()
                    .data(serde_json::json!("no helper bound to session_id")))
            }
        }
    }
}

/// True when an agent CLI's `session/load` error means the session id is
/// already live inside the CLI (not missing). Copilot reports this as a
/// "… is already loaded" message under `-32602`; we match that stable
/// substring (in message or data) rather than the code. `load_session`
/// uses it to re-bind an orphan session instead of failing the resume.
fn is_already_loaded_error(err: &acp::Error) -> bool {
    let msg = err.message.to_ascii_lowercase();
    if msg.contains("already loaded") {
        return true;
    }
    err.data
        .as_ref()
        .and_then(|d| d.as_str())
        .map(|s| s.to_ascii_lowercase().contains("already loaded"))
        .unwrap_or(false)
}

impl MasterClient {
    async fn request_permission(
        &self,
        mut args: acp::schema::v1::RequestPermissionRequest,
    ) -> acp::Result<acp::schema::v1::RequestPermissionResponse> {
        let sid = args.session_id.clone();
        let interaction_token = format!("permission:{}", args.tool_call.tool_call_id);
        // The shared agent CLI can ask permission for an orphan session
        // (its owning tab closed mid-turn). With no helper to ask, answer
        // `Cancelled` — a well-formed "user dismissed it" the agent handles
        // by aborting the tool call. Never return an error to the shared CLI
        // here: a hard failure can make it drop the whole connection and take
        // every other tab down with it.
        let (route_key, helper_id, forwarder) =
            match self.route_for_with_key(&sid, "request_permission").await {
                Ok(route) => route,
                Err(_) => {
                    tracing::info!(
                        target: "master",
                        op = "request_permission",
                        session_id = ?sid,
                        "orphan session permission request answered with Cancelled"
                    );
                    return Ok(acp::schema::v1::RequestPermissionResponse::new(
                        acp::schema::v1::RequestPermissionOutcome::Cancelled,
                    ));
                }
            };
        let interaction = begin_interaction(&self.state, &route_key, interaction_token).await;
        tracing::info!(
            target: "master",
            step = "agent→helper",
            op = "request_permission",
            helper_id = ?helper_id,
            session_id = ?sid,
            "forwarding permission request to helper"
        );
        if let Some(agent_instance_id) = self.agent_instance_id {
            self.state
                .session_mcp_capabilities
                .stamp_server_identity_for_instance(&sid, agent_instance_id, &mut args.meta)
                .await;
        } else {
            self.state
                .session_mcp_capabilities
                .stamp_server_identity(&sid, &mut args.meta)
                .await;
        }
        let resp = forwarder.request_permission(args).await;
        if let Err(ref e) = resp {
            tracing::warn!(
                target: "master",
                op = "request_permission",
                helper_id = ?helper_id,
                session_id = ?sid,
                error = %e,
                "helper returned error for permission request"
            );
        }
        finish_interaction(&self.state, interaction).await;
        resp
    }

    async fn session_notification(
        &self,
        mut args: acp::schema::v1::SessionNotification,
    ) -> acp::Result<()> {
        let sid = args.session_id.clone();
        // Discriminator for "what KIND of notification this is" — useful
        // when scrolling logs to see prompt/turn lifecycle without
        // tracing the full payload.
        let kind = notification_kind(&args);
        if matches!(
            &args.update,
            acp::schema::v1::SessionUpdate::ToolCall(_)
                | acp::schema::v1::SessionUpdate::ToolCallUpdate(_)
        ) {
            if let Some(agent_instance_id) = self.agent_instance_id {
                self.state
                    .session_mcp_capabilities
                    .stamp_server_identity_for_instance(&sid, agent_instance_id, &mut args.meta)
                    .await;
            } else {
                self.state
                    .session_mcp_capabilities
                    .stamp_server_identity(&sid, &mut args.meta)
                    .await;
            }
        }
        // Snapshot the sender, the per-route drop counter, AND the
        // owning helper_id under one map lock. `helper_id` is the
        // identity key the Closed-cleanup path uses to make sure a
        // rebinding race (helper A disconnects → helper B re-uses the
        // same SessionId via `load_session`) doesn't make us delete
        // the *new* helper's entry. Without that check, the sequence
        //
        //   1. we snapshot A's `notif_tx`
        //   2. helper B rebinds `sid` to its own route via load_session
        //   3. our `try_send` on A's tx returns `Closed` (A's channel
        //      receiver was dropped when A disconnected)
        //   4. `map.remove(&sid)` would clobber B's freshly-installed
        //      route
        //
        // would silently break notification delivery for B.
        let route = {
            let map = self.state.session_to_helper.lock().await;
            self.route_from_table(&map, &sid).map(|r| {
                (
                    r.helper_id,
                    r.agent_instance_id,
                    r.notif_tx.clone(),
                    Arc::clone(&r.consecutive_drops),
                )
            })
        };
        match route {
            Some((snap_helper_id, snap_agent_instance_id, tx, drops)) => {
                use std::sync::atomic::Ordering;
                if kind == "usage_update" {
                    let mut args = args;
                    let mut pending = self.state.pending_usage.lock().await;
                    if let Some((pending_owner, pending_notification)) =
                        pending.get_for_instance(&sid, snap_agent_instance_id)
                    {
                        if *pending_owner == snap_helper_id {
                            if let (
                                acp::schema::v1::SessionUpdate::UsageUpdate(previous),
                                acp::schema::v1::SessionUpdate::UsageUpdate(incoming),
                            ) = (&pending_notification.update, &mut args.update)
                            {
                                if incoming.cost.is_none() {
                                    incoming.cost = previous.cost.clone();
                                }
                            }
                        }
                    }
                    pending.insert_for_instance(
                        sid.clone(),
                        snap_agent_instance_id,
                        (snap_helper_id, args),
                    );
                    drop(pending);
                    self.state
                        .usage_generation
                        .send_modify(|generation| *generation = generation.wrapping_add(1));
                    return Ok(());
                }
                // `try_send` rather than `send().await`: a slow helper
                // pipe must not back-pressure this trait method, which
                // is driven by the agent CLI's I/O loop and is shared
                // across every helper. Blocking here would freeze
                // notification delivery for everyone.
                match tx.try_send(args) {
                    Ok(()) => {
                        // First successful send after one or more drops
                        // is the recovery point — summarize and reset.
                        let dropped = drops.swap(0, Ordering::SeqCst);
                        if dropped > 0 {
                            tracing::info!(
                                target: "master",
                                session_id = ?sid,
                                kind = %kind,
                                dropped = dropped,
                                "helper notification channel drained — backpressure cleared"
                            );
                        }
                        // Per-streamed-chunk; trace-only so default debug logs
                        // stay readable. Turn-level flow is in `prompt_timing`.
                        tracing::trace!(
                            target: "master",
                            step = "agent→helper",
                            op = "session_notification",
                            session_id = ?sid,
                            kind = %kind,
                            delivered = true,
                            "routed agent CLI notification to helper"
                        );
                    }
                    Err(mpsc::error::TrySendError::Full(_)) => {
                        // The helper isn't draining fast enough. Drop
                        // this update rather than queue forever — the
                        // user will see a chunk gap, which is the
                        // least-bad option vs. unbounded memory growth
                        // or master-wide stall. Warn ONCE per stall
                        // (first drop); subsequent drops in the same
                        // stall increment silently and are reported in
                        // aggregate on recovery.
                        let prior = drops.fetch_add(1, Ordering::SeqCst);
                        if prior == 0 {
                            tracing::warn!(
                                target: "master",
                                session_id = ?sid,
                                kind = %kind,
                                capacity = NOTIF_CHANNEL_CAPACITY,
                                "helper notification channel full — dropping updates (subsequent drops in this stall will be silent until drain)"
                            );
                        }
                    }
                    Err(mpsc::error::TrySendError::Closed(_)) => {
                        // Helper went away between our lookup and our
                        // send. Drop the routing entry so subsequent
                        // notifications don't repeat the same warning
                        // (and the map doesn't grow forever). The
                        // `serve_helper` cleanup path also retains-out
                        // these entries on graceful disconnect; this
                        // path catches the race where send fails before
                        // that runs.
                        //
                        // CRITICAL: only remove if the entry STILL
                        // is the exact route we snapshotted. A
                        // freshly-issued `load_session` can have
                        // rebound the same SessionId to a new channel,
                        // even for the same helper, between our snapshot and now —
                        // clobbering that new entry would silently
                        // break notification delivery for the new route.
                        let gate = match self.agent_instance_id {
                            Some(instance_id) => {
                                session_lifecycle_gate_for_instance(&self.state, &sid, instance_id)
                                    .await
                            }
                            None => session_lifecycle_gate(&self.state, &sid).await,
                        };
                        let _guard = gate.lock().await;
                        let mut map = self.state.session_to_helper.lock().await;
                        let current = match self.agent_instance_id {
                            Some(instance_id) => map.get_for_instance(&sid, instance_id),
                            None => map.get(&sid),
                        };
                        match current {
                            Some(current)
                                if current.helper_id == snap_helper_id
                                    && current.notif_tx.same_channel(&tx) =>
                            {
                                if let Some(instance_id) = self.agent_instance_id {
                                    map.remove_for_instance(&sid, instance_id);
                                } else {
                                    map.remove(&sid);
                                }
                                tracing::warn!(
                                    target: "master",
                                    session_id = ?sid,
                                    kind = %kind,
                                    helper_id = ?snap_helper_id,
                                    "helper notification channel closed — helper likely disconnected; dropping update and routing entry"
                                );
                            }
                            Some(current) => {
                                tracing::info!(
                                    target: "master",
                                    session_id = ?sid,
                                    kind = %kind,
                                    stale_helper_id = ?snap_helper_id,
                                    current_helper_id = ?current.helper_id,
                                    "helper notification channel closed but SessionId has been rebound — dropping update, leaving new route intact"
                                );
                            }
                            None => {
                                // Entry already gone (likely the
                                // `serve_helper` cleanup raced ahead
                                // of us). Nothing to do.
                                tracing::debug!(
                                    target: "master",
                                    session_id = ?sid,
                                    kind = %kind,
                                    "helper notification channel closed and routing entry already cleaned up"
                                );
                            }
                        }
                    }
                }
            }
            None => {
                tracing::warn!(
                    target: "master",
                    session_id = ?sid,
                    kind = %kind,
                    "agent CLI emitted session_notification for unknown SessionId — no helper to route to"
                );
            }
        }
        Ok(())
    }

    async fn write_text_file(
        &self,
        args: acp::schema::v1::WriteTextFileRequest,
    ) -> acp::Result<acp::schema::v1::WriteTextFileResponse> {
        let sid = args.session_id.clone();
        let (helper_id, forwarder) = self.route_for(&sid, "write_text_file").await?;
        tracing::info!(
            target: "master",
            step = "agent→helper",
            op = "write_text_file",
            helper_id = ?helper_id,
            session_id = ?sid,
            "forwarding fs/write_text_file to helper"
        );
        forwarder.write_text_file(args).await
    }

    async fn read_text_file(
        &self,
        args: acp::schema::v1::ReadTextFileRequest,
    ) -> acp::Result<acp::schema::v1::ReadTextFileResponse> {
        let sid = args.session_id.clone();
        let (helper_id, forwarder) = self.route_for(&sid, "read_text_file").await?;
        tracing::info!(
            target: "master",
            step = "agent→helper",
            op = "read_text_file",
            helper_id = ?helper_id,
            session_id = ?sid,
            "forwarding fs/read_text_file to helper"
        );
        forwarder.read_text_file(args).await
    }

    async fn create_terminal(
        &self,
        args: acp::schema::v1::CreateTerminalRequest,
    ) -> acp::Result<acp::schema::v1::CreateTerminalResponse> {
        let sid = args.session_id.clone();
        let (helper_id, forwarder) = self.route_for(&sid, "create_terminal").await?;
        tracing::info!(
            target: "master",
            step = "agent→helper",
            op = "create_terminal",
            helper_id = ?helper_id,
            session_id = ?sid,
            args_len = args.args.len(),
            "forwarding terminal/create to helper"
        );
        forwarder.create_terminal(args).await
    }

    async fn terminal_output(
        &self,
        args: acp::schema::v1::TerminalOutputRequest,
    ) -> acp::Result<acp::schema::v1::TerminalOutputResponse> {
        let sid = args.session_id.clone();
        let (helper_id, forwarder) = self.route_for(&sid, "terminal_output").await?;
        tracing::debug!(
            target: "master",
            step = "agent→helper",
            op = "terminal_output",
            helper_id = ?helper_id,
            session_id = ?sid,
            terminal_id = ?args.terminal_id,
            "forwarding terminal/output to helper"
        );
        forwarder.terminal_output(args).await
    }

    async fn release_terminal(
        &self,
        args: acp::schema::v1::ReleaseTerminalRequest,
    ) -> acp::Result<acp::schema::v1::ReleaseTerminalResponse> {
        let sid = args.session_id.clone();
        let (helper_id, forwarder) = self.route_for(&sid, "release_terminal").await?;
        tracing::info!(
            target: "master",
            step = "agent→helper",
            op = "release_terminal",
            helper_id = ?helper_id,
            session_id = ?sid,
            terminal_id = ?args.terminal_id,
            "forwarding terminal/release to helper"
        );
        forwarder.release_terminal(args).await
    }

    async fn wait_for_terminal_exit(
        &self,
        args: acp::schema::v1::WaitForTerminalExitRequest,
    ) -> acp::Result<acp::schema::v1::WaitForTerminalExitResponse> {
        let sid = args.session_id.clone();
        let (helper_id, forwarder) = self.route_for(&sid, "wait_for_terminal_exit").await?;
        tracing::info!(
            target: "master",
            step = "agent→helper",
            op = "wait_for_terminal_exit",
            helper_id = ?helper_id,
            session_id = ?sid,
            terminal_id = ?args.terminal_id,
            "forwarding terminal/wait_for_exit to helper"
        );
        forwarder.wait_for_terminal_exit(args).await
    }

    async fn kill_terminal(
        &self,
        args: acp::schema::v1::KillTerminalRequest,
    ) -> acp::Result<acp::schema::v1::KillTerminalResponse> {
        let sid = args.session_id.clone();
        let (helper_id, forwarder) = self.route_for(&sid, "kill_terminal").await?;
        tracing::info!(
            target: "master",
            step = "agent→helper",
            op = "kill_terminal",
            helper_id = ?helper_id,
            session_id = ?sid,
            terminal_id = ?args.terminal_id,
            "forwarding terminal/kill to helper"
        );
        forwarder.kill_terminal(args).await
    }
}

/// Short, log-friendly tag for a `SessionNotification`'s update
/// variant. Just enough to grep — "this turn started chunking",
/// "this turn called a tool", "this turn ended".
fn notification_kind(notif: &acp::schema::v1::SessionNotification) -> &'static str {
    use acp::schema::v1::SessionUpdate::*;
    match &notif.update {
        AgentMessageChunk { .. } => "agent_message_chunk",
        AgentThoughtChunk { .. } => "agent_thought_chunk",
        UserMessageChunk { .. } => "user_message_chunk",
        ToolCall(_) => "tool_call",
        ToolCallUpdate(_) => "tool_call_update",
        Plan(_) => "plan",
        CurrentModeUpdate { .. } => "current_mode_update",
        AvailableCommandsUpdate { .. } => "available_commands_update",
        UsageUpdate(_) => "usage_update",
        _ => "other",
    }
}

/// `acp::Agent` impl wired into one helper's `AgentSideConnection`.
/// Each helper gets its own `HelperHandler` instance.
#[derive(Clone)]
struct HelperHandler {
    helper_id: HelperId,
    /// The agent CLI this helper is bound to. Resolved lazily during
    /// `initialize` from the helper's declared `_meta.wta.agent_id`
    /// (+ `model`): the master reconstructs the command from that id and
    /// never executes a command string off the pipe (falling back to the
    /// master default when no / unknown id is declared). Reused by every
    /// later request on this connection. The async `OnceCell` serializes
    /// concurrent `initialize` requests so only the published binding can
    /// acquire an agent and register this helper.
    agent: AgentCell,
    state: Arc<MasterStateInner>,
    /// Serializes complete session replacement transactions for this helper.
    /// Shared by every cloned request handler, while unrelated helpers retain
    /// their own independent gate. This is always acquired before state locks.
    replacement_gate: Arc<Mutex<()>>,
    /// Notification fan-in for this helper. `new_session` /
    /// `load_session` writes `(SessionId → this sender)` into
    /// `state.session_to_helper` so future agent-CLI notifications
    /// land here. The helper's serve loop drains the matching
    /// receiver and writes notifications back over the
    /// `AgentSideConnection`.
    notif_tx: mpsc::Sender<acp::schema::v1::SessionNotification>,
    /// The same helper's outbound connection back to its pipe, held
    /// as a `Weak` to break a reference cycle.
    ///
    /// `HelperHandler` is moved INTO `AgentSideConnection::new`, so
    /// the conn owns the handler. If we then stored a strong `Arc`
    /// back to that same conn here, the conn would never drop after
    /// helper disconnect (its own internally-held handler keeps a
    /// strong ref to itself), leaking one conn + helper state per
    /// disconnect across the master's lifetime. `Weak` lets the
    /// conn die when all its external strong refs go away
    /// (`serve_helper`'s local + every `HelperRoute.forwarder`),
    /// after which `upgrade()` returns `None` and the handler can't
    /// fire any more outbound requests — which is the right behaviour
    /// since the conn is being torn down.
    ///
    /// Shared with `serve_helper` via `OnceLock`: the conn doesn't
    /// exist until `AgentSideConnection::new()` returns, but
    /// `serve_helper` populates this slot strictly before `handle_io`
    /// starts polling, so any inbound request observed by a handler
    /// sees a populated slot.
    agent_side_slot: Arc<OnceLock<conn::AgentLink>>,
}

impl HelperHandler {
    async fn publish_pending_owner(&self, owner_tab_id: Option<String>) -> acp::Result<()> {
        let _guard = self.state.tab_ownership_gate.lock().await;
        let helper_is_retired = self
            .state
            .closing_session_helpers
            .lock()
            .await
            .contains(&self.helper_id)
            || self
                .state
                .destructive_session_helpers
                .lock()
                .await
                .contains(&self.helper_id);
        let blocked_by_fence = if let Some(owner_tab_id) = owner_tab_id.as_deref() {
            let blocked_by_unresolved = self
                .state
                .unresolved_owner_retirements
                .lock()
                .await
                .remove(&self.helper_id)
                .is_some_and(|safety| safety.rejects(owner_tab_id));
            let mut fences = self.state.tab_retirement_fences.lock().await;
            fences.retain(|fence_tab_id, fence| {
                if fence_tab_id != owner_tab_id
                    && fence.phase == TabRetirementPhase::CompletedAwaitingDisconnect
                {
                    fence.outgoing_helpers.remove(&self.helper_id);
                }
                fence.phase == TabRetirementPhase::Fencing || !fence.outgoing_helpers.is_empty()
            });
            let blocked_by_tab = match fences.get_mut(owner_tab_id) {
                Some(fence)
                    if fence.phase == TabRetirementPhase::Fencing
                        || fence.outgoing_helpers.contains(&self.helper_id) =>
                {
                    fence.outgoing_helpers.insert(self.helper_id);
                    true
                }
                Some(_) => {
                    // Terminal only creates a replacement helper after it has
                    // received completion. This helper is outside the captured
                    // outgoing generation, so consuming the completed fence is
                    // safe and prevents it from blocking the replacement.
                    fences.remove(owner_tab_id);
                    false
                }
                None => false,
            };
            blocked_by_tab || blocked_by_unresolved
        } else {
            false
        };
        if helper_is_retired || blocked_by_fence {
            self.state
                .closing_session_helpers
                .lock()
                .await
                .insert(self.helper_id);
            self.state
                .destructive_session_helpers
                .lock()
                .await
                .insert(self.helper_id);
            return Err(acp::Error::invalid_params().data(serde_json::json!({
                "message": "the owning tab's outgoing helper generation has been retired"
            })));
        }
        self.state
            .pending_session_helpers
            .lock()
            .await
            .insert(self.helper_id, owner_tab_id.clone());
        if let Some(owner_tab_id) = owner_tab_id {
            self.state
                .helper_meta
                .lock()
                .await
                .entry(self.helper_id)
                .or_default()
                .owner_tab_id = Some(owner_tab_id);
        }
        Ok(())
    }

    async fn commit_pending_session(&self, session_id: &acp::schema::v1::SessionId) -> bool {
        let _guard = self.state.tab_ownership_gate.lock().await;
        if self
            .state
            .closing_session_helpers
            .lock()
            .await
            .contains(&self.helper_id)
            || self
                .state
                .destructive_session_helpers
                .lock()
                .await
                .contains(&self.helper_id)
        {
            return false;
        }
        let owner_tab_id = self
            .state
            .pending_session_helpers
            .lock()
            .await
            .get(&self.helper_id)
            .cloned()
            .flatten();
        if let Some(owner_tab_id) = owner_tab_id.as_deref() {
            let fences = self.state.tab_retirement_fences.lock().await;
            if fences.get(owner_tab_id).is_some_and(|fence| {
                fence.phase == TabRetirementPhase::Fencing
                    || fence.outgoing_helpers.contains(&self.helper_id)
            }) {
                return false;
            }
        }
        let mut meta = self.state.helper_meta.lock().await;
        let entry = meta.entry(self.helper_id).or_default();
        if let Some(owner_tab_id) = owner_tab_id {
            entry.owner_tab_id = Some(owner_tab_id);
        }
        entry.last_session_id = Some(session_id.clone());
        self.state
            .pending_session_helpers
            .lock()
            .await
            .remove(&self.helper_id);
        true
    }

    async fn finish_failed_pending_session(&self) {
        let pending_mcp = self
            .state
            .pending_session_mcp
            .lock()
            .await
            .remove(&self.helper_id);
        let _guard = self.state.tab_ownership_gate.lock().await;
        let destructive = self
            .state
            .destructive_session_helpers
            .lock()
            .await
            .contains(&self.helper_id);
        self.state
            .pending_session_helpers
            .lock()
            .await
            .remove(&self.helper_id);
        let closing = if destructive {
            self.state
                .closing_session_helpers
                .lock()
                .await
                .contains(&self.helper_id)
        } else {
            self.state
                .closing_session_helpers
                .lock()
                .await
                .remove(&self.helper_id)
        };
        if closing {
            self.state.helper_meta.lock().await.remove(&self.helper_id);
        }
        self.state.session_transaction_changed.notify_waiters();
        drop(_guard);
        if let Some(pending_mcp) = pending_mcp {
            self.state
                .session_mcp_capabilities
                .cancel(&pending_mcp)
                .await;
        }
    }

    async fn close_session_for_destroyed_tab(
        &self,
        agent: &AgentCli,
        session_id: &acp::schema::v1::SessionId,
    ) -> acp::Result<ReplacedSessionCleanup> {
        let destructive = self
            .state
            .destructive_session_helpers
            .lock()
            .await
            .contains(&self.helper_id);
        let result = close_and_retire_owned_session(
            &self.state,
            self.helper_id,
            agent,
            session_id,
            tokio::time::Instant::now() + SESSION_CLOSE_TIMEOUT,
            destructive,
        )
        .await;
        if destructive
            && self
                .state
                .active_retirement_helpers
                .lock()
                .await
                .contains(&self.helper_id)
        {
            let outcome = result
                .as_ref()
                .copied()
                .unwrap_or(ReplacedSessionCleanup::LogicalFallback);
            let mut outcomes = self.state.closing_session_results.lock().await;
            outcomes
                .entry(self.helper_id)
                .and_modify(|current| {
                    if outcome == ReplacedSessionCleanup::LogicalFallback
                        || *current == ReplacedSessionCleanup::NotOwned
                    {
                        *current = outcome;
                    }
                })
                .or_insert(outcome);
        }
        result
    }

    /// Snapshot the populated `AgentSideConnection` for this helper.
    /// Must only be called from request handlers driven by
    /// `handle_io` (which `serve_helper` polls strictly after the
    /// slot is set).
    ///
    /// Two failure modes, both returning `internal_error`:
    ///   * Slot not yet set — a real bug (shouldn't happen given the
    ///     ordering above).
    ///   * `Weak::upgrade` returns `None` — the conn has already been
    ///     dropped (helper disconnect path); we have no way to route
    ///     a fresh request anyway.
    fn forwarder_for_route(&self, op: &'static str) -> acp::Result<conn::AgentLink> {
        let link = self.agent_side_slot.get().ok_or_else(|| {
            tracing::error!(
                target: "master",
                op = op,
                helper_id = ?self.helper_id,
                "agent_side_slot empty inside helper request handler — bug; serve_helper must populate it before handle_io polls"
            );
            acp::Error::internal_error()
                .data(serde_json::json!("agent_side_slot not yet set"))
        })?;
        Ok(link.clone())
    }

    /// The agent CLI this helper bound to during `initialize`. Returns
    /// `internal_error` if called before `initialize` resolved the
    /// binding — a protocol violation by the helper, never expected in
    /// the normal handshake order.
    fn resolved_agent(&self, op: &'static str) -> acp::Result<Arc<AgentCli>> {
        self.agent.get().cloned().ok_or_else(|| {
            tracing::error!(
                target: "master",
                op = op,
                helper_id = ?self.helper_id,
                "helper request arrived before initialize bound an agent — protocol violation"
            );
            acp::Error::internal_error().data(serde_json::json!(
                "no agent bound; initialize must come first"
            ))
        })
    }

    /// Forward `session/new` to this helper's bound agent CLI with a
    /// timeout (moved to the master per #268) plus ACP telemetry. The
    /// timeout breaks an ACP cancellation-safety deadlock so a hung
    /// agent surfaces as an error instead of wedging the helper.
    async fn forward_new_session_to_agent(
        &self,
        args: acp::schema::v1::NewSessionRequest,
        timeout: std::time::Duration,
    ) -> acp::Result<acp::schema::v1::NewSessionResponse> {
        let timeout_secs = timeout.as_secs();
        let started = std::time::Instant::now();
        let agent = self.resolved_agent("new_session")?;
        let result = tokio::time::timeout(timeout, agent.conn.new_session(args)).await;
        let (failure_kind, acp_error_code) = match &result {
            Ok(Ok(_)) => ("", 0),
            Ok(Err(e)) => ("AcpError", e.code.into()),
            Err(_) => ("Timeout", 0),
        };
        crate::telemetry::log_acp_new_session_complete(
            started.elapsed().as_secs_f64() * 1000.0,
            matches!(result, Ok(Ok(_))),
            "MasterForward",
            failure_kind,
            acp_error_code,
        );
        result.map_err(|_| {
            let message = format!("agent CLI session/new timed out after {timeout_secs}s");
            tracing::error!(
                target: "master",
                step = "helper→agent",
                op = "new_session",
                helper_id = ?self.helper_id,
                timeout_secs,
                "agent CLI session/new timed out"
            );
            acp::Error::new(-32603, message.clone()).data(serde_json::json!({
                "message": message
            }))
        })?
    }

    fn load_session_timeout_error(
        &self,
        timeout: std::time::Duration,
        phase: &'static str,
    ) -> acp::Error {
        let timeout_secs = timeout.as_secs();
        let message = format!("agent CLI session/load timed out after {timeout_secs}s");
        tracing::error!(
            target: "master",
            step = "helper→agent",
            op = "load_session",
            helper_id = ?self.helper_id,
            phase,
            timeout_secs,
            "agent CLI session/load timed out"
        );
        acp::Error::new(-32603, message.clone()).data(serde_json::json!({
            "message": message
        }))
    }

    /// Forward `session/load` to this helper's bound agent CLI under the
    /// master's deadline. This deadline must expire before the helper's
    /// outer 60-second timeout so the replacement transaction can roll back
    /// routing and MCP state before the helper falls back to `session/new`.
    async fn forward_load_session_to_agent(
        &self,
        args: acp::schema::v1::LoadSessionRequest,
        rpc_timeout: std::time::Duration,
        total_timeout: std::time::Duration,
    ) -> acp::Result<acp::schema::v1::LoadSessionResponse> {
        let agent = self.resolved_agent("load_session")?;
        tokio::time::timeout(rpc_timeout, agent.conn.load_session(args))
            .await
            .map_err(|_| self.load_session_timeout_error(total_timeout, "agent_rpc"))?
    }

    async fn rollback_and_maybe_close_loaded_target(
        &self,
        agent: &AgentCli,
        session_id: &acp::schema::v1::SessionId,
        previous: Option<HelperRoute>,
        previous_used_same_agent: bool,
        timeout: std::time::Duration,
    ) -> SwappedSessionRouteRollback {
        let gate =
            session_lifecycle_gate_for_instance(&self.state, session_id, agent.instance_id).await;
        let _guard = gate.lock().await;
        let rollback = {
            let mut routes = self.state.session_to_helper.lock().await;
            rollback_swapped_session_route_locked(&mut routes, self.helper_id, session_id, previous)
        };
        let should_close = match rollback {
            SwappedSessionRouteRollback::Restored => !previous_used_same_agent,
            SwappedSessionRouteRollback::OwnershipChanged {
                current_agent_instance_id,
            } => current_agent_instance_id != Some(agent.instance_id),
        };
        if should_close {
            // Keep the SessionId lifecycle gate held through the send so a
            // same-agent rebind cannot start after the safety check.
            self.best_effort_close_loaded_target(agent, session_id, timeout)
                .await;
        }
        rollback
    }

    async fn best_effort_close_loaded_target(
        &self,
        agent: &AgentCli,
        session_id: &acp::schema::v1::SessionId,
        timeout: std::time::Duration,
    ) {
        if !agent_supports_session_close(agent) || timeout.is_zero() {
            return;
        }
        match tokio::time::timeout(
            timeout,
            agent
                .conn
                .close_session(acp::schema::v1::CloseSessionRequest::new(
                    session_id.clone(),
                )),
        )
        .await
        {
            Ok(Ok(_)) => tracing::info!(
                target: "master",
                step = "helper→agent",
                op = "rollback_close_loaded_target",
                helper_id = ?self.helper_id,
                session_id = %session_id,
                outcome = "closed",
                "closed newly loaded target after predecessor close failed"
            ),
            Ok(Err(error)) => tracing::warn!(
                target: "master",
                step = "helper→agent",
                op = "rollback_close_loaded_target",
                helper_id = ?self.helper_id,
                session_id = %session_id,
                outcome = "acp_error",
                error = %error,
                "failed to close newly loaded target during rollback"
            ),
            Err(_) => tracing::warn!(
                target: "master",
                step = "helper→agent",
                op = "rollback_close_loaded_target",
                helper_id = ?self.helper_id,
                session_id = %session_id,
                outcome = "timeout",
                timeout_ms = timeout.as_millis() as u64,
                "timed out closing newly loaded target during rollback"
            ),
        }
    }
}

impl HelperHandler {
    async fn get_or_initialize_agent<F, Fut>(&self, acquire: F) -> Result<Arc<AgentCli>>
    where
        F: FnMut() -> Fut,
        Fut: Future<Output = Result<Arc<AgentCli>>>,
    {
        let agent = self
            .agent
            .get_or_try_init(|| acquire_and_bind_agent(&self.state, self.helper_id, acquire))
            .await?;
        Ok(Arc::clone(agent))
    }

    async fn session_mcp_endpoint_for_session(
        &self,
        agent: &AgentCli,
        wta_meta: &crate::session_registry::WtaMeta,
        operation: &str,
    ) -> acp::Result<Option<String>> {
        if wta_meta.proposal_mcp.as_deref() != Some("http-v1") {
            return Ok(None);
        }
        if !agent
            .cached_init_resp
            .agent_capabilities
            .mcp_capabilities
            .http
        {
            tracing::error!(
                target: "session_mcp",
                helper_id = ?self.helper_id,
                op = operation,
                source = %agent.source,
                "helper requested session MCP after agent HTTP support disappeared"
            );
            return Err(acp::Error::internal_error().data(serde_json::json!(
                "session MCP is unavailable because the agent does not support HTTP MCP"
            )));
        }
        session_mcp::endpoint_for(&self.state, &agent.source)
            .await
            .map(Some)
            .map_err(|error| {
                let error_chain = format!("{error:#}");
                tracing::error!(
                    target: "session_mcp",
                    helper_id = ?self.helper_id,
                    op = operation,
                    source = %agent.source,
                    error = %error_chain,
                    "session MCP endpoint became unavailable after initialize"
                );
                acp::Error::internal_error().data(serde_json::json!(format!(
                    "session MCP endpoint unavailable: {error_chain}"
                )))
            })
    }

    async fn initialize(
        &self,
        mut args: acp::schema::v1::InitializeRequest,
    ) -> acp::Result<acp::schema::v1::InitializeResponse> {
        // The helper declares which agent this tab wants in `_meta.wta`
        // by *identity* (id + model). Strip the namespace so it can never
        // reach an agent CLI, then resolve the command the master will
        // actually spawn. Crucially we NEVER execute a command string off
        // the pipe: `resolve_agent_selection` reconstructs the command
        // from the declared id (only for known, GPO-allowed ids) and
        // otherwise falls back to the trusted `--agent` default. See
        // `resolve_agent_selection` for the full policy.
        let wta_meta = crate::session_registry::extract_wta_meta(&mut args.meta);
        let requested_control = match wta_meta.control_client.as_deref() {
            Some("sidebar-history-v1") => true,
            Some(_) => {
                return Err(acp::Error::invalid_params().data(serde_json::json!({
                    "message": "unsupported WTA control client"
                })));
            }
            None => false,
        };
        if requested_control && wta_meta.startup_intent.is_some() {
            return Err(acp::Error::invalid_request()
                .data("history control clients cannot request agent startup"));
        }
        if wta_meta
            .startup_intent
            .as_deref()
            .is_some_and(|intent| intent != "retry")
        {
            return Err(acp::Error::invalid_params().data("unsupported startup intent"));
        }
        {
            let mut roles = self.state.helper_roles.lock().await;
            match (roles.get(&self.helper_id).copied(), requested_control) {
                (Some(HelperRole::SidebarHistoryControl), true) => {}
                (Some(HelperRole::SidebarHistoryControl), false)
                | (Some(HelperRole::Agent), true) => {
                    return Err(acp::Error::invalid_request().data(serde_json::json!({
                        "message": "helper role cannot change after initialize"
                    })));
                }
                (Some(HelperRole::Agent), false) => {}
                (None, true) => {
                    roles.insert(self.helper_id, HelperRole::SidebarHistoryControl);
                }
                (None, false) => {
                    roles.insert(self.helper_id, HelperRole::Agent);
                }
            }
        }
        if requested_control {
            tracing::debug!(
                target: "master",
                helper_id = ?self.helper_id,
                control_client = "sidebar-history-v1",
                "initialized master-local control client without binding an agent"
            );
            return Ok(
                acp::schema::v1::InitializeResponse::new(args.protocol_version).agent_info(
                    acp::schema::v1::Implementation::new(
                        "wta-master-control",
                        env!("CARGO_PKG_VERSION"),
                    )
                    .title("Windows Terminal Agent control service"),
                ),
            );
        }
        let supplied_cloud_models: Vec<crate::app::AcpModelInfo> = wta_meta
            .cloud_models
            .as_deref()
            .and_then(|raw| match serde_json::from_str(raw) {
                Ok(models) => Some(models),
                Err(error) => {
                    tracing::warn!(
                        target: "master",
                        helper_id = ?self.helper_id,
                        %error,
                        "helper supplied invalid cloud model catalog metadata"
                    );
                    None
                }
            })
            .unwrap_or_default();
        let ResolvedAgentSelection {
            command: agent_cmd,
            agent_id,
            source: agent_source,
            explicit_selection,
        } = resolve_agent_selection(
            &self.state.default_agent_cmd,
            self.state.default_agent_id.as_deref(),
            self.state.allowed_agent_ids.as_ref(),
            wta_meta.agent_id.as_deref(),
            wta_meta.model.as_deref(),
            wta_meta.agent_source.as_deref(),
            wta_meta.wsl_distro.as_deref(),
            self.helper_id,
        )?;
        tracing::info!(
            target: "master",
            step = "helper→agent",
            op = "initialize",
            helper_id = ?self.helper_id,
            protocol_version = ?args.protocol_version,
            requested_agent_id = ?wta_meta.agent_id,
            resolved_agent_cmd = %agent_cmd,
            resolved_agent_id = ?agent_id,
            resolved_agent_source = %agent_source,
            "resolving agent CLI for helper"
        );
        let supplied_cloud_models =
            if matches!(&agent_source, crate::agent_source::AgentSource::Host) {
                supplied_cloud_models
            } else {
                if !supplied_cloud_models.is_empty() {
                    tracing::warn!(
                        target: "master",
                        helper_id = ?self.helper_id,
                        resolved_agent_source = %agent_source,
                        "ignoring Host cloud model catalog metadata from WSL helper"
                    );
                }
                Vec::new()
            };
        let provider_binding = resolve_provider_binding(
            &self.state,
            agent_id.as_deref(),
            &agent_source,
            wta_meta.provider_binding.as_deref(),
            explicit_selection,
        )
        .await
        .map_err(|error| {
            tracing::error!(
                target: "master",
                op = "initialize",
                helper_id = ?self.helper_id,
                agent_id = ?agent_id,
                "failed to resolve custom model binding: {error:#}"
            );
            helper_initialize_error(HelperInitializeFailure::ProviderResolution, &error)
        })?;

        let command_intent = CommandIntent::for_builtin_selection(
            explicit_selection == ExplicitAgentSelection::Accepted,
        );
        if wta_meta.startup_intent.as_deref() == Some("retry") {
            let key = command_intent.scope_key(
                agent_admission_key_with_provider(
                    &agent_cmd,
                    agent_id.as_deref(),
                    &agent_source,
                    &provider_binding,
                ),
                agent_id.as_deref(),
            );
            self.state
                .startup_registry
                .retry(&key)
                .await
                .map_err(|error| {
                    helper_initialize_error(HelperInitializeFailure::AgentStartup, &error)
                })?;
        }
        let agent = self
            .get_or_initialize_agent(|| {
                get_or_spawn_agent(
                    &self.state,
                    &agent_cmd,
                    agent_id.as_deref(),
                    &agent_source,
                    command_intent,
                    provider_binding.clone(),
                    supplied_cloud_models.clone(),
                )
            })
            .await
            .map_err(|e| {
                let error_chain = format!("{e:#}");
                tracing::error!(
                    target: "master",
                    op = "initialize",
                    helper_id = ?self.helper_id,
                    agent_cmd = %agent_cmd,
                    error = %error_chain,
                    "failed to spawn/resolve agent CLI for helper"
                );
                helper_initialize_error(HelperInitializeFailure::AgentStartup, &e)
            })?;
        let session_mcp_available = if agent
            .cached_init_resp
            .agent_capabilities
            .mcp_capabilities
            .http
        {
            match session_mcp::endpoint_for(&self.state, &agent.source).await {
                Ok(_) => true,
                Err(error) => {
                    tracing::warn!(
                        target: "session_mcp",
                        helper_id = ?self.helper_id,
                        source = %agent.source,
                        error = %format!("{error:#}"),
                        "session MCP is unavailable for helper source"
                    );
                    false
                }
            }
        } else {
            false
        };

        // Replay the CLI's own initialize response (re-forwarding returns
        // empty `agent_info` on most backends, blanking the agent bar), adding
        // only our private helper-facing cloud catalog metadata. The original
        // third-party response capabilities remain untouched.
        match initialize_response_for_agent(&agent, session_mcp_available).await {
            Ok(response) => Ok(response),
            Err(error) => {
                tracing::warn!(
                    target: "master",
                    helper_id = ?self.helper_id,
                    %error,
                    "failed to serialize private cloud model catalog metadata"
                );
                Ok(agent.cached_init_resp.clone())
            }
        }
    }

    async fn authenticate(
        &self,
        mut args: acp::schema::v1::AuthenticateRequest,
    ) -> acp::Result<acp::schema::v1::AuthenticateResponse> {
        let agent = self.resolved_agent("authenticate")?;
        if !agent
            .cached_init_resp
            .auth_methods
            .iter()
            .any(|method| method.id() == &args.method_id)
        {
            return Err(
                acp::Error::invalid_params().data("authentication method was not advertised")
            );
        }
        let attempt_id = take_auth_attempt_id(&mut args)?;
        let subscriber = self
            .state
            .helper_ext_subscribers
            .lock()
            .await
            .get(&self.helper_id)
            .cloned();
        if attempt_id.is_some() && subscriber.is_none() {
            return Err(acp::Error::internal_error().data("authentication helper disconnected"));
        }
        let bridge = {
            let mut bridges = self.state.agent_authentication.lock().await;
            Arc::clone(bridges.entry(agent.instance_id).or_insert_with(|| {
                Arc::new(AgentAuthenticationBridge {
                    gate: Mutex::new(()),
                    stderr: AgentStderrLog::new("agent"),
                })
            }))
        };
        let browser_attempt =
            (matches!(agent.resolved_agent_id.as_str(), "antigravity" | "gemini")
                || agent.resolved_agent_id.starts_with("custom:"))
            .then_some(attempt_id)
            .flatten();
        tracing::info!(
            target: "master",
            step = "helper→agent",
            op = "authenticate",
            helper_id = ?self.helper_id,
            "forwarding authenticate"
        );
        let (response, result) = tokio::sync::oneshot::channel();
        tokio::task::spawn_local(forward_shared_authentication(
            bridge,
            browser_attempt,
            subscriber,
            async move {
                authentication_result_for_helper(
                    agent.conn.authenticate(args).await,
                    attempt_id.is_some(),
                )
            },
            response,
        ));
        result.await.map_err(|_| acp::Error::internal_error())?
    }

    async fn close_session(
        &self,
        args: acp::schema::v1::CloseSessionRequest,
    ) -> acp::Result<acp::schema::v1::CloseSessionResponse> {
        let _replacement_guard = self.replacement_gate.lock().await;
        let agent = self.resolved_agent("close_session")?;
        let session_id = args.session_id;
        let cleanup = close_and_retire_replaced_session(
            &self.state,
            self.helper_id,
            &agent,
            &session_id,
            SESSION_CLOSE_TIMEOUT,
        )
        .await?;
        if cleanup == ReplacedSessionCleanup::NotOwned {
            return Err(acp::Error::invalid_params().data(serde_json::json!({
                "message": format!("session {session_id} is not owned by this helper")
            })));
        }
        self.state.helper_meta.lock().await.remove(&self.helper_id);
        tracing::info!(
            target: "master",
            helper_id = ?self.helper_id,
            session_id = %session_id,
            cleanup = ?cleanup,
            "closed helper-owned ACP session"
        );
        Ok(acp::schema::v1::CloseSessionResponse::new())
    }

    async fn new_session(
        &self,
        args: acp::schema::v1::NewSessionRequest,
    ) -> acp::Result<acp::schema::v1::NewSessionResponse> {
        let _replacement_guard = self.replacement_gate.lock().await;
        // Pull our `_meta.wta` payload off the request before forwarding
        // to the agent CLI. Two reasons we strip here and not after the
        // RPC: (1) the spec lets third-party agents reject unknown
        // top-level meta keys, so anything not under their own
        // namespace must not leak through master; (2) we record the
        // helper-supplied `pane_session_id` against the session id in
        // B-4 — keeping the extract here means the binding is captured
        // in the same place as the routing entry.
        let mut args = args;
        let wta_meta = crate::session_registry::extract_wta_meta(&mut args.meta);
        self.publish_pending_owner(wta_meta.owner_tab_id.clone())
            .await?;
        let previous_session_id = self
            .state
            .helper_meta
            .lock()
            .await
            .get(&self.helper_id)
            .and_then(|meta| meta.last_session_id.clone());
        let cwd_for_registry = args.cwd.clone();
        let agent = match self.resolved_agent("new_session") {
            Ok(agent) => agent,
            Err(error) => {
                self.finish_failed_pending_session().await;
                return Err(error);
            }
        };
        if let Some(previous_session_id) = previous_session_id.as_ref() {
            let cleanup = match close_and_retire_replaced_session(
                &self.state,
                self.helper_id,
                &agent,
                previous_session_id,
                SESSION_CLOSE_TIMEOUT,
            )
            .await
            {
                Ok(cleanup) => cleanup,
                Err(error) => {
                    self.finish_failed_pending_session().await;
                    return Err(error);
                }
            };
            {
                let mut meta = self.state.helper_meta.lock().await;
                if meta
                    .get(&self.helper_id)
                    .and_then(|meta| meta.last_session_id.as_ref())
                    == Some(previous_session_id)
                {
                    meta.entry(self.helper_id).or_default().last_session_id = None;
                }
            }
            tracing::info!(
                target: "master",
                helper_id = ?self.helper_id,
                old_session_id = %previous_session_id,
                cleanup = ?cleanup,
                "finished predecessor cleanup before session/new"
            );
        }
        let session_mcp_endpoint = match self
            .session_mcp_endpoint_for_session(&agent, &wta_meta, "new_session")
            .await
        {
            Ok(endpoint) => endpoint,
            Err(error) => {
                self.finish_failed_pending_session().await;
                return Err(error);
            }
        };
        let session_mcp = if let Some(endpoint) = session_mcp_endpoint {
            let pending = self
                .state
                .session_mcp_capabilities
                .prepare(agent.instance_id, None)
                .await;
            self.state
                .pending_session_mcp
                .lock()
                .await
                .insert(self.helper_id, pending.clone());
            args.mcp_servers
                .push(session_mcp::server_config(&endpoint, &pending));
            Some(pending)
        } else {
            None
        };
        tracing::info!(
            target: "master",
            step = "helper→agent",
            op = "new_session",
            helper_id = ?self.helper_id,
            mcp_servers = args.mcp_servers.len(),
            pane_session_id = ?wta_meta.pane_session_id,
            "forwarding new_session"
        );
        let mut resp = match self
            .forward_new_session_to_agent(
                args,
                std::time::Duration::from_secs(SESSION_NEW_TIMEOUT_SECS),
            )
            .await
        {
            Ok(response) => response,
            Err(error) => {
                self.finish_failed_pending_session().await;
                if let Some(pending) = session_mcp.as_ref() {
                    self.state.session_mcp_capabilities.cancel(pending).await;
                }
                return Err(error);
            }
        };
        if let Some(pending) = session_mcp.as_ref() {
            let bound = self
                .state
                .session_mcp_capabilities
                .bind(pending, resp.session_id.clone())
                .await;
            self.state
                .pending_session_mcp
                .lock()
                .await
                .remove(&self.helper_id);
            if !bound {
                tracing::warn!(
                    target: "session_mcp",
                    session_id = %resp.session_id,
                    "session MCP capability disappeared before session binding"
                );
            }
        }
        let (available_models, current_model_id) =
            crate::protocol::acp::model_select::models_from_new_session(&resp);
        let forwarder = match self.forwarder_for_route("new_session") {
            Ok(forwarder) => forwarder,
            Err(error) => {
                if let Some(pending) = session_mcp.as_ref() {
                    self.state.session_mcp_capabilities.cancel(pending).await;
                }
                // The agent has already created this session, but the helper
                // forwarder disappeared before normal route installation.
                // Establish temporary ownership so the standard gated close
                // path can physically retire the otherwise-unreachable session.
                bind_session_route(
                    &self.state,
                    resp.session_id.clone(),
                    HelperRoute {
                        helper_id: self.helper_id,
                        agent_instance_id: agent.instance_id,
                        notif_tx: self.notif_tx.clone(),
                        forwarder: None,
                        consecutive_drops: Arc::new(std::sync::atomic::AtomicU64::new(0)),
                    },
                )
                .await;
                if let Err(cleanup_error) = close_and_retire_replaced_session(
                    &self.state,
                    self.helper_id,
                    &agent,
                    &resp.session_id,
                    SESSION_CLOSE_TIMEOUT,
                )
                .await
                {
                    tracing::warn!(
                        target: "master",
                        helper_id = ?self.helper_id,
                        session_id = %resp.session_id,
                        error = ?cleanup_error,
                        "failed to retire session/new result after helper forwarder disappeared"
                    );
                }
                self.finish_failed_pending_session().await;
                return Err(error);
            }
        };
        // Record routing entry BEFORE returning so the helper can't
        // race a session/update notification.
        let registry_size = bind_session_route(
            &self.state,
            resp.session_id.clone(),
            HelperRoute {
                helper_id: self.helper_id,
                agent_instance_id: agent.instance_id,
                notif_tx: self.notif_tx.clone(),
                forwarder: Some(forwarder),
                consecutive_drops: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            },
        )
        .await;
        if self
            .state
            .closing_session_helpers
            .lock()
            .await
            .contains(&self.helper_id)
        {
            let cleanup = self
                .close_session_for_destroyed_tab(&agent, &resp.session_id)
                .await;
            self.finish_failed_pending_session().await;
            let cleanup = cleanup?;
            if cleanup == ReplacedSessionCleanup::NotOwned {
                retire_unbound_session_state(&self.state, &resp.session_id).await;
            }
            tracing::info!(
                target: "master",
                helper_id = ?self.helper_id,
                session_id = %resp.session_id,
                cleanup = ?cleanup,
                "closed ACP session created after its owning tab was destroyed"
            );
            crate::session_registry::inject_wta_meta(
                &mut resp.meta,
                &crate::session_registry::WtaMeta {
                    session_result: Some("retired".to_string()),
                    ..Default::default()
                },
            );
            return Ok(resp);
        }
        // Mirror the binding into the live-session registry. Lock
        // ordering matches the doc on `MasterStateInner::registry`:
        // `session_to_helper` is no longer held here, so the upsert
        // can't deadlock against `drop_sessions_for_helper`.
        let mut info =
            crate::session_registry::SessionInfo::new(resp.session_id.clone(), cwd_for_registry);
        info.provider_id = Some(agent.resolved_agent_id.clone());
        info.pane_session_id = wta_meta.pane_session_id;
        // Stamp the row as a Live agent-pane session. Without this, the
        // row lands in master's registry with status=cli_source=origin=None,
        // and helper-side session management routing treats it as Historical (the default
        // fallback in session_info_to_agent_session). Enter on it then
        // tries to resume and fails with "unknown CLI" since cli_source
        // is None. Agent-pane sessions never get a SessionStarted hook
        // (those fire for shell-pane agents through native CLI hooks
        // only), so master is the only one that can fill these fields.
        info.status = Some(crate::agent_sessions::AgentStatus::Idle);
        info.cli_source = agent.cli_source.clone();
        info.location = agent.source.session_location();
        info.origin = Some(crate::agent_sessions::SessionOrigin::AgentPane);
        info.last_activity_at_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .ok()
            .map(|d| d.as_millis() as u64);
        self.state.registry.upsert(info.clone()).await;
        // Commit ownership only if the tab's outgoing helper generation has
        // not been retired concurrently.
        if !self.commit_pending_session(&resp.session_id).await {
            let cleanup = self
                .close_session_for_destroyed_tab(&agent, &resp.session_id)
                .await;
            self.finish_failed_pending_session().await;
            let cleanup = cleanup?;
            if cleanup == ReplacedSessionCleanup::NotOwned {
                retire_unbound_session_state(&self.state, &resp.session_id).await;
            }
            tracing::info!(
                target: "master",
                helper_id = ?self.helper_id,
                session_id = %resp.session_id,
                cleanup = ?cleanup,
                "closed ACP session committed concurrently with tab destruction"
            );
            crate::session_registry::inject_wta_meta(
                &mut resp.meta,
                &crate::session_registry::WtaMeta {
                    session_result: Some("retired".to_string()),
                    ..Default::default()
                },
            );
            return Ok(resp);
        }
        // helper so their mirrors learn about this new row without
        // having to re-run `session/list`. The disconnecting-helper
        // race is benign: if a peer disconnects between us picking it
        // up here and the actual write, the prune path in
        // `broadcast_ext_to_helpers` cleans up its subscriber slot.
        crate::master::broadcast_ext_to_helpers(
            &self.state,
            crate::session_registry::build_session_added_notification(&info),
        )
        .await;
        crate::master::broadcast_ext_to_helpers(
            &self.state,
            crate::session_registry::build_sessions_changed_notification(),
        )
        .await;
        // Trace the model the agent actually selected for this session at
        // INFO. When the WT `acpModel` setting is empty (the "agent default"
        // case) we forward no setSessionModel, so this current_model_id from
        // the agent's NewSessionResponse is the only INFO-level record of
        // which model is really in effect — the acp-client current_model_id
        // line is debug-only. The explicit case is already covered by the
        // "forwarding set_session_model" log.
        let agent_model_count = available_models.len();
        tracing::info!(
            target: "master",
            step = "helper→agent",
            op = "new_session",
            helper_id = ?self.helper_id,
            session_id = ?resp.session_id,
            registry_size = registry_size,
            current_model_id = ?current_model_id,
            available_models = agent_model_count,
            "session bound to helper"
        );
        Ok(resp)
    }

    async fn load_session(
        &self,
        args: acp::schema::v1::LoadSessionRequest,
    ) -> acp::Result<acp::schema::v1::LoadSessionResponse> {
        self.load_session_with_timeout(
            args,
            std::time::Duration::from_secs(SESSION_LOAD_TIMEOUT_SECS),
        )
        .await
    }

    async fn load_session_with_timeout(
        &self,
        args: acp::schema::v1::LoadSessionRequest,
        timeout: std::time::Duration,
    ) -> acp::Result<acp::schema::v1::LoadSessionResponse> {
        let deadline = tokio::time::Instant::now() + timeout;
        let _replacement_guard = tokio::time::timeout_at(deadline, self.replacement_gate.lock())
            .await
            .map_err(|_| self.load_session_timeout_error(timeout, "replacement_gate"))?;
        let mut args = args;
        let wta_meta = crate::session_registry::extract_wta_meta(&mut args.meta);
        self.publish_pending_owner(wta_meta.owner_tab_id.clone())
            .await?;
        let session_id = args.session_id.clone();
        let previous_session_id = self
            .state
            .helper_meta
            .lock()
            .await
            .get(&self.helper_id)
            .and_then(|meta| meta.last_session_id.clone());
        let rollback_reserve = previous_session_id
            .as_ref()
            .is_some_and(|sid| sid != &session_id)
            .then(|| SESSION_ROLLBACK_CLOSE_TIMEOUT.min(timeout / 2))
            .unwrap_or_default();
        let cwd_for_registry = args.cwd.clone();
        tracing::info!(
            target: "master",
            step = "helper→agent",
            op = "load_session",
            helper_id = ?self.helper_id,
            session_id = ?session_id,
            pane_session_id = ?wta_meta.pane_session_id,
            "forwarding load_session"
        );
        // Pre-register routing BEFORE awaiting the agent CLI.
        //
        // Unlike `new_session`, the SessionId for `load_session` is a
        // request input (the resume target) so we already know it.
        // Agents commonly replay the session's history as a burst of
        // `session/update` notifications *while* `load_session` is
        // still executing on their side. If we waited for the response
        // to install the routing entry, those early notifications hit
        // `MasterClient::session_notification` with an unknown sid and
        // get dropped — the user-visible symptom is "I see no scroll-
        // back when I resume". Pre-registration closes that window.
        //
        // We do NOT pre-upsert into the live-session registry: peer
        // helpers shouldn't observe a row that the load could still
        // fail on. On success we upsert + broadcast `session_added`
        // atomically; on failure we just unregister routing without
        // any peer-visible flicker.
        let agent = match self.resolved_agent("load_session") {
            Ok(agent) => agent,
            Err(error) => {
                self.finish_failed_pending_session().await;
                return Err(error);
            }
        };
        let forwarder = match self.forwarder_for_route("load_session") {
            Ok(forwarder) => forwarder,
            Err(error) => {
                self.finish_failed_pending_session().await;
                return Err(error);
            }
        };
        let previous_target_route = swap_session_route(
            &self.state,
            session_id.clone(),
            HelperRoute {
                helper_id: self.helper_id,
                agent_instance_id: agent.instance_id,
                notif_tx: self.notif_tx.clone(),
                forwarder: Some(forwarder),
                consecutive_drops: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            },
        )
        .await;
        let previous_target_used_same_agent = previous_target_route
            .as_ref()
            .is_some_and(|route| route.agent_instance_id == agent.instance_id);
        // Orphan re-bind fast path: this session's previous helper
        // disconnected but the shared CLI still has it loaded (tracked in
        // `orphaned_sessions` under this agent's key). Re-attach onto the
        // routing pre-registered above WITHOUT a `session/load` round-trip —
        // the CLI already has the session, and forwarding a load would be
        // rejected "already loaded", or (if the orphan turn is still running)
        // wedge behind it and hang the pane on "Resuming…". Any in-flight
        // turn now streams its `session/update`s to this new helper. Scoped
        // to `agent.cmd_key` so we only re-bind sessions this exact CLI still
        // holds (a crashed+respawned CLI's set was dropped by `reap_agent`).
        let is_orphan_rebind = {
            let mut orphans = self.state.orphaned_sessions.lock().await;
            let removed = orphans
                .get_mut(&agent.cmd_key)
                .is_some_and(|set| set.remove(&session_id));
            if orphans.get(&agent.cmd_key).is_some_and(HashSet::is_empty) {
                orphans.remove(&agent.cmd_key);
            }
            removed
        };
        // Both a re-bind and a real `session/load` resume the session; only a
        // genuine load failure rolls back. Resolve the response, then register
        // the resumed row once for either success path.
        let mut session_mcp = None;
        let mut loaded_target_physically = false;
        let mut rebound_existing_session = false;
        let mut resp = if is_orphan_rebind {
            tracing::info!(
                target: "master",
                step = "helper→agent",
                op = "load_session",
                helper_id = ?self.helper_id,
                session_id = ?session_id,
                "re-binding orphan session without a session/load round-trip"
            );
            acp::schema::v1::LoadSessionResponse::new()
        } else {
            let session_mcp_endpoint = match self
                .session_mcp_endpoint_for_session(&agent, &wta_meta, "load_session")
                .await
            {
                Ok(endpoint) => endpoint,
                Err(error) => {
                    self.finish_failed_pending_session().await;
                    rollback_swapped_session_route(
                        &self.state,
                        self.helper_id,
                        agent.instance_id,
                        &session_id,
                        previous_target_route,
                    )
                    .await;
                    return Err(error);
                }
            };
            session_mcp = if let Some(endpoint) = session_mcp_endpoint {
                let pending = self
                    .state
                    .session_mcp_capabilities
                    .prepare(agent.instance_id, Some(session_id.clone()))
                    .await;
                self.state
                    .pending_session_mcp
                    .lock()
                    .await
                    .insert(self.helper_id, pending.clone());
                args.mcp_servers
                    .push(session_mcp::server_config(&endpoint, &pending));
                Some(pending)
            } else {
                None
            };
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            let load_rpc_timeout = remaining.saturating_sub(rollback_reserve);
            let load_result = if load_rpc_timeout.is_zero() {
                Err(self.load_session_timeout_error(timeout, "agent_rpc"))
            } else {
                self.forward_load_session_to_agent(args, load_rpc_timeout, timeout)
                    .await
            };
            match load_result {
                Ok(resp) => {
                    loaded_target_physically = true;
                    resp
                }
                // Fallback for an orphan we didn't track (e.g. it predates
                // this master): the CLI reports "already loaded", so re-bind
                // onto the pre-registered routing just like the fast path.
                Err(err) if is_already_loaded_error(&err) => {
                    rebound_existing_session = true;
                    if let Some(pending) = session_mcp.take() {
                        self.state.session_mcp_capabilities.cancel(&pending).await;
                        self.state
                            .pending_session_mcp
                            .lock()
                            .await
                            .remove(&self.helper_id);
                    }
                    tracing::info!(
                        target: "master",
                        step = "helper→agent",
                        op = "load_session",
                        helper_id = ?self.helper_id,
                        session_id = ?session_id,
                        "re-binding session already loaded in the shared CLI"
                    );
                    acp::schema::v1::LoadSessionResponse::new()
                }
                Err(err) => {
                    self.finish_failed_pending_session().await;
                    if let Some(pending) = session_mcp.as_ref() {
                        self.state.session_mcp_capabilities.cancel(pending).await;
                    }
                    // Roll back the pre-registration. Only `session_to_helper`
                    // needs touching — we never wrote to `registry` and we
                    // never broadcast `session_added`, so peers never saw
                    // this row.
                    let route_rollback = self
                        .rollback_and_maybe_close_loaded_target(
                            &agent,
                            &session_id,
                            previous_target_route,
                            previous_target_used_same_agent,
                            deadline
                                .saturating_duration_since(tokio::time::Instant::now())
                                .min(rollback_reserve),
                        )
                        .await;
                    tracing::warn!(
                        target: "master",
                        helper_id = ?self.helper_id,
                        session_id = ?session_id,
                        route_rollback = ?route_rollback,
                        error = %err,
                        "load_session failed; rolled back routing entry"
                    );
                    return Err(err);
                }
            }
        };

        if self
            .state
            .closing_session_helpers
            .lock()
            .await
            .contains(&self.helper_id)
        {
            if let Some(pending) = session_mcp.as_ref() {
                self.state.session_mcp_capabilities.cancel(pending).await;
            }
            let cleanup_result = self
                .close_session_for_destroyed_tab(&agent, &session_id)
                .await;
            let cleanup_result = match cleanup_result {
                Ok(mut cleanup) => {
                    let mut predecessor_error = None;
                    if let Some(previous_session_id) = previous_session_id
                        .as_ref()
                        .filter(|sid| *sid != &session_id)
                    {
                        match self
                            .close_session_for_destroyed_tab(&agent, previous_session_id)
                            .await
                        {
                            Ok(predecessor_cleanup) => {
                                if cleanup == ReplacedSessionCleanup::NotOwned {
                                    cleanup = predecessor_cleanup;
                                }
                            }
                            Err(error) => predecessor_error = Some(error),
                        }
                    }
                    predecessor_error.map_or(Ok(cleanup), Err)
                }
                Err(error) => Err(error),
            };
            self.finish_failed_pending_session().await;
            let cleanup = cleanup_result?;
            tracing::info!(
                target: "master",
                helper_id = ?self.helper_id,
                session_id = %session_id,
                cleanup = ?cleanup,
                "closed ACP session loaded after its owning tab was destroyed"
            );
            crate::session_registry::inject_wta_meta(
                &mut resp.meta,
                &crate::session_registry::WtaMeta {
                    session_result: Some("retired".to_string()),
                    ..Default::default()
                },
            );
            return Ok(resp);
        }

        if let Some(previous_session_id) = previous_session_id
            .as_ref()
            .filter(|sid| *sid != &session_id)
        {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            let close_timeout = remaining
                .saturating_sub(rollback_reserve)
                .min(SESSION_CLOSE_TIMEOUT);
            let close_result = if close_timeout.is_zero() {
                Err(self.load_session_timeout_error(timeout, "predecessor_close"))
            } else {
                close_and_retire_replaced_session(
                    &self.state,
                    self.helper_id,
                    &agent,
                    previous_session_id,
                    close_timeout,
                )
                .await
            };
            let cleanup = match close_result {
                Ok(cleanup) => cleanup,
                Err(error) => {
                    self.finish_failed_pending_session().await;
                    if let Some(pending) = session_mcp.as_ref() {
                        self.state.session_mcp_capabilities.cancel(pending).await;
                    }
                    let route_rollback = if loaded_target_physically {
                        self.rollback_and_maybe_close_loaded_target(
                            &agent,
                            &session_id,
                            previous_target_route,
                            previous_target_used_same_agent,
                            deadline
                                .saturating_duration_since(tokio::time::Instant::now())
                                .min(rollback_reserve),
                        )
                        .await
                    } else if is_orphan_rebind || rebound_existing_session {
                        rollback_orphan_rebind(
                            &self.state,
                            self.helper_id,
                            &agent.cmd_key,
                            agent.instance_id,
                            &session_id,
                            previous_target_route,
                        )
                        .await
                    } else {
                        rollback_swapped_session_route(
                            &self.state,
                            self.helper_id,
                            agent.instance_id,
                            &session_id,
                            previous_target_route,
                        )
                        .await
                    };
                    tracing::error!(
                        target: "master",
                        helper_id = ?self.helper_id,
                        old_session_id = %previous_session_id,
                        target_session_id = %session_id,
                        route_rollback = ?route_rollback,
                        "predecessor close failed after session/load; target transaction rolled back"
                    );
                    return Err(error);
                }
            };
            tracing::info!(
                target: "master",
                helper_id = ?self.helper_id,
                old_session_id = %previous_session_id,
                new_session_id = %session_id,
                cleanup = ?cleanup,
                "finished predecessor cleanup after successful session/load"
            );
        }

        if is_orphan_rebind || rebound_existing_session {
            self.state
                .orphaned_tabs
                .lock()
                .await
                .retain(|_, (key, _, orphan_session_id)| {
                    key != &agent.cmd_key || orphan_session_id != &session_id
                });
        }

        if let Some(pending) = session_mcp.as_ref() {
            let bound = self
                .state
                .session_mcp_capabilities
                .bind(pending, session_id.clone())
                .await;
            self.state
                .pending_session_mcp
                .lock()
                .await
                .remove(&self.helper_id);
            if !bound {
                tracing::warn!(
                    target: "session_mcp",
                    session_id = %session_id,
                    "session MCP capability disappeared before load binding"
                );
            }
        }

        let (available_models, current_model_id) =
            update_model_switch_channel_from_load(&session_id, &resp);
        if !available_models.is_empty() || current_model_id.is_some() {
            tracing::info!(
                target: "master",
                step = "helper→agent",
                op = "load_session",
                helper_id = ?self.helper_id,
                session_id = ?session_id,
                current_model_id = ?current_model_id,
                available_models = available_models.len(),
                "updated model selector from load_session response"
            );
        }

        // Register the resumed row (Live + tagged) — shared by the real-load
        // and orphan-re-bind paths.
        let mut info =
            crate::session_registry::SessionInfo::new(session_id.clone(), cwd_for_registry);
        info.provider_id = Some(agent.resolved_agent_id.clone());
        info.pane_session_id = wta_meta.pane_session_id;
        info.status = Some(crate::agent_sessions::AgentStatus::Idle);
        info.cli_source = agent.cli_source.clone();
        info.location = agent.source.session_location();
        info.origin = Some(crate::agent_sessions::SessionOrigin::AgentPane);
        info.last_activity_at_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .ok()
            .map(|d| d.as_millis() as u64);
        // Carry the title (and updated_at) forward from the row that already
        // exists for this sid so the resumed Live row stays identifiable
        // (master seeds the registry at startup with disk-derived chat titles;
        // a naked `SessionInfo::new` upsert would blank them to "—" in the
        // session-management view).
        if let Some(existing) = self.state.registry.lookup(&session_id).await {
            if info.title.is_none() {
                info.title = existing.title;
            }
            if info.updated_at.is_none() {
                info.updated_at = existing.updated_at;
            }
        }
        self.state.registry.upsert(info.clone()).await;
        // Commit ownership only if the tab's outgoing helper generation has
        // not been retired concurrently.
        if !self.commit_pending_session(&session_id).await {
            if let Some(pending) = session_mcp.as_ref() {
                self.state.session_mcp_capabilities.cancel(pending).await;
            }
            let cleanup = self
                .close_session_for_destroyed_tab(&agent, &session_id)
                .await;
            self.finish_failed_pending_session().await;
            let cleanup = cleanup?;
            if cleanup == ReplacedSessionCleanup::NotOwned {
                retire_unbound_session_state(&self.state, &session_id).await;
            }
            tracing::info!(
                target: "master",
                helper_id = ?self.helper_id,
                session_id = %session_id,
                cleanup = ?cleanup,
                "closed ACP session committed concurrently with tab destruction"
            );
            crate::session_registry::inject_wta_meta(
                &mut resp.meta,
                &crate::session_registry::WtaMeta {
                    session_result: Some("retired".to_string()),
                    ..Default::default()
                },
            );
            return Ok(resp);
        }
        crate::master::broadcast_ext_to_helpers(
            &self.state,
            crate::session_registry::build_session_added_notification(&info),
        )
        .await;
        crate::master::broadcast_ext_to_helpers(
            &self.state,
            crate::session_registry::build_sessions_changed_notification(),
        )
        .await;
        Ok(resp)
    }

    async fn set_session_mode(
        &self,
        args: acp::schema::v1::SetSessionModeRequest,
    ) -> acp::Result<acp::schema::v1::SetSessionModeResponse> {
        self.resolved_agent("set_session_mode")?
            .conn
            .set_session_mode(args)
            .await
    }

    // Forward config-option changes (incl. model selection) — the
    // `set_session_config_option` capability (driven by the ACP
    // `ConfigOptionUpdate` notifications the helper already handles)
    // and the trait default returns method_not_found, so anything
    // that flows through this path would also silently fail.
    async fn set_session_config_option(
        &self,
        args: acp::schema::v1::SetSessionConfigOptionRequest,
    ) -> acp::Result<acp::schema::v1::SetSessionConfigOptionResponse> {
        tracing::info!(
            target: "master",
            step = "helper→agent",
            op = "set_session_config_option",
            helper_id = ?self.helper_id,
            session_id = ?args.session_id,
            "forwarding set_session_config_option"
        );
        self.resolved_agent("set_session_config_option")?
            .conn
            .set_session_config_option(args)
            .await
    }

    /// Route the schema-1.1-dropped `session/set_model` request through this
    /// helper's bound AgentCli. The AgentCli owns the selector metadata and its
    /// MethodNotFound downgrade, so another pooled agent cannot overwrite it.
    async fn set_session_model(
        &self,
        args: conn::SetSessionModelRequest,
    ) -> acp::Result<conn::SetSessionModelResponse> {
        tracing::info!(
            target: "master",
            step = "helper→agent",
            op = "set_session_model",
            helper_id = ?self.helper_id,
            session_id = ?args.session_id,
            model = %args.model_id,
            "routing set_session_model for bound agent"
        );
        let agent = self.resolved_agent("set_session_model")?;
        crate::protocol::acp::model_select::apply_session_model(
            &agent.conn,
            args.session_id,
            args.model_id,
        )
        .await?;
        Ok(conn::SetSessionModelResponse::default())
    }

    /// Answer `session/list` from our own registry (NOT by proxying the
    /// helper's call to the agent CLI). The registry holds both live
    /// sessions and the historical rows seeded at startup / rescan from
    /// the agent's own `session/list`, Class-A-filtered by the
    /// `agent_pane_origin` index. Proxying the
    /// helper's call directly would bypass that merge + filter.
    ///
    /// The response carries our `pane_session_id` inside the standard
    /// `_meta.wta` namespace so the helper can join it with WT pane
    /// state for routing decisions in B-10/B-11.
    async fn list_sessions(
        &self,
        _args: acp::schema::v1::ListSessionsRequest,
    ) -> acp::Result<acp::schema::v1::ListSessionsResponse> {
        // Lock-order safety: this call only takes the registry mutex
        // (sub-µs hashmap snapshot, no awaits inside the critical
        // section). `drop_sessions_for_helper` mutates the registry
        // by calling `registry.remove(sid)` *after* releasing
        // `session_to_helper`'s mutex (see lock-order comment on
        // `MasterStateInner::registry`). Both operations are
        // serialized by the registry's own internal mutex, so any
        // ordering between a concurrent helper-drop and this
        // snapshot is acceptable:
        //   - snapshot first  → caller sees the about-to-drop sid;
        //                       the subsequent `session_removed`
        //                       broadcast reconciles it on the
        //                       caller's mirror.
        //   - drop first      → snapshot omits the sid; caller never
        //                       saw it as live, so nothing to clean up.
        // No torn-state window because the registry holds a
        // tokio::sync::Mutex<HashMap<...>> internally; each
        // upsert/remove/snapshot is one full hashmap op.
        let snapshot = self.state.registry.effective_snapshot().await;
        tracing::info!(
            target: "master",
            op = "list_sessions",
            helper_id = ?self.helper_id,
            count = snapshot.len(),
            "answering session/list from master registry"
        );
        let sessions: Vec<acp::schema::v1::SessionInfo> = snapshot
            .into_iter()
            .map(|s| crate::session_registry::to_acp_session_info(&s))
            .collect();
        Ok(acp::schema::v1::ListSessionsResponse::new(sessions))
    }

    async fn prompt(
        &self,
        args: acp::schema::v1::PromptRequest,
        responder: acp::Responder<serde_json::Value>,
    ) -> acp::Result<()> {
        let helper_id = self.helper_id;
        tracing::info!(
            target: "master",
            step = "helper→agent",
            op = "prompt",
            helper_id = ?helper_id,
            session_id = ?args.session_id,
            content_chunks = args.prompt.len(),
            "forwarding prompt to agent CLI (non-blocking)"
        );
        let started = std::time::Instant::now();
        // Forward WITHOUT awaiting the turn: awaiting here would block this
        // helper's dispatch loop for the whole turn, so a reentrant
        // request_permission / create_terminal the agent issues mid-turn could
        // never be read back off the same loop — a cross-loop deadlock that
        // wedges the shared agent CLI. Register a continuation instead so the
        // loop stays free; the response is delivered to `responder` when the
        // agent replies. See ClientLink::prompt_forwarding.
        let session_id = args.session_id.clone();
        let agent = self.resolved_agent("prompt")?;
        {
            let mut watches = self.state.prompted_agent_pane_sessions.lock().await;
            let watch = watches.entry(session_id.clone()).or_default();
            watch.in_flight_prompts = watch.in_flight_prompts.saturating_add(1);
            watch.first_adopted_title = None;
            watch.deadline = None;
        }
        let watch_state = Arc::clone(&self.state);
        let watch_session_id = session_id.clone();
        let send_result = agent
            .conn
            .prompt_forwarding(args, move |resp| async move {
                let elapsed_ms = started.elapsed().as_millis() as u64;
                {
                    let mut watches = watch_state.prompted_agent_pane_sessions.lock().await;
                    if let Some(watch) = watches.get_mut(&watch_session_id) {
                        watch.in_flight_prompts = watch.in_flight_prompts.saturating_sub(1);
                        if watch.in_flight_prompts == 0 {
                            watch.deadline =
                                Some(tokio::time::Instant::now() + AGENT_PANE_TITLE_SETTLE_WINDOW);
                        }
                    }
                }
                match &resp {
                    Ok(ok) => tracing::info!(
                        target: "master",
                        step = "helper→agent",
                        op = "prompt",
                        helper_id = ?helper_id,
                        stop_reason = ?ok.stop_reason,
                        elapsed_ms,
                        "prompt completed"
                    ),
                    Err(err) => tracing::warn!(
                        target: "master",
                        step = "helper→agent",
                        op = "prompt",
                        helper_id = ?helper_id,
                        error = %err,
                        elapsed_ms,
                        "prompt failed"
                    ),
                }
                // Deliver the turn result to the helper that issued the prompt.
                // This callback runs on the SHARED agent-CLI connection's
                // dispatch loop, so a delivery error must NEVER propagate: if
                // the helper's tab closed mid-turn its channel is gone, and
                // returning that error would tear the shared CLI connection
                // down and every other tab with it. Swallow it — the orphan
                // turn's result just has nowhere to go.
                if let Err(err) = conn::respond_enum(
                    responder,
                    resp.map(acp::schema::v1::AgentResponse::PromptResponse),
                ) {
                    tracing::info!(
                        target: "master",
                        op = "prompt",
                        helper_id = ?helper_id,
                        error = %err,
                        "dropping orphan prompt result (helper gone)"
                    );
                }
                Ok(())
            })
            .await;
        if let Err(err) = send_result {
            let mut watches = self.state.prompted_agent_pane_sessions.lock().await;
            if let Some(watch) = watches.get_mut(&session_id) {
                watch.in_flight_prompts = watch.in_flight_prompts.saturating_sub(1);
                if watch.in_flight_prompts == 0 && watch.deadline.is_none() {
                    watches.remove(&session_id);
                }
            }
            return Err(err);
        }
        Ok(())
    }

    async fn cancel(&self, args: acp::schema::v1::CancelNotification) -> acp::Result<()> {
        tracing::info!(
            target: "master",
            step = "helper→agent",
            op = "cancel",
            helper_id = ?self.helper_id,
            session_id = ?args.session_id,
            "forwarding cancel"
        );
        self.resolved_agent("cancel")?.conn.cancel(args).await
    }

    /// Master answers our own `_intellterm.wta/*` ext methods locally
    /// (without round-tripping to the agent CLI); anything we don't
    /// recognize is forwarded so future agent-native extension methods
    /// still work. Routing + param decoding go through
    /// [`parse_ext_request`](crate::session_registry::parse_ext_request) so the
    /// ACP-1.0 leading-`_` normalization lives in one place and the match below
    /// is exhaustive (a new method is a compile error until it is handled,
    /// instead of silently falling through to the agent CLI).
    async fn ext_method(
        &self,
        args: acp::schema::v1::ExtRequest,
    ) -> acp::Result<acp::schema::v1::ExtResponse> {
        use crate::session_registry::WtaExtRequest as Req;
        tracing::debug!(
            target: "master",
            op = "ext_method",
            method = %args.method,
            helper_id = ?self.helper_id,
            "routing ext_method"
        );
        let request = crate::session_registry::parse_ext_request(args);
        let is_control = self
            .state
            .helper_roles
            .lock()
            .await
            .get(&self.helper_id)
            .copied()
            == Some(HelperRole::SidebarHistoryControl);
        if is_control
            && !matches!(
                &request,
                Req::SessionsList(_)
                    | Req::SessionActivate(_)
                    | Req::SessionActivationStatus(_)
                    | Req::Malformed { .. }
            )
        {
            tracing::warn!(
                target: "master",
                helper_id = ?self.helper_id,
                "rejected non-control extension request from unbound client"
            );
            return Err(acp::Error::invalid_request().data(serde_json::json!({
                "message": "control client may only list, activate, or query session activations"
            })));
        }
        match request {
            Req::FocusSession(p) => handle_focus_session(&self.state, &p).await,
            Req::SessionsList(p) => {
                // Not `resolved_agent`: `wta sessions list` reaches this method
                // without binding an agent, and that is a valid read-only
                // caller — not a protocol violation worth erroring on.
                let agent = self.agent.get().cloned();
                handle_sessions_list(&self.state, agent.as_ref(), &p).await
            }
            Req::SessionActivate(p) => handle_session_activate(&self.state, &p).await,
            Req::SessionActivationStatus(p) => {
                handle_session_activation_status(&self.state, &p).await
            }
            Req::SessionHook(ev) => handle_session_hook(&self.state, ev, false).await,
            Req::SessionBornBound(ev, wsl_distro) => {
                handle_session_born_bound(&self.state, ev, wsl_distro).await
            }
            Req::SessionResumeDispatched(p) => {
                handle_session_resume_dispatched(&self.state, &p).await
            }
            Req::SessionFocus(p) => handle_session_focus(&self.state, &p).await,
            Req::CloseTabSession(p) => handle_close_tab_session(&self.state, &p, false).await,
            Req::SourcePaneSessionByPane(p) => {
                handle_source_pane_session_by_pane(&self.state, &p).await
            }
            Req::ForwardToAgent(raw) => {
                self.resolved_agent("ext_method")?
                    .conn
                    .ext_method(raw)
                    .await
            }
            Req::Malformed { method, error } => {
                tracing::warn!(
                    target: "master",
                    op = "ext_method",
                    %method,
                    %error,
                    helper_id = ?self.helper_id,
                    "rejecting malformed ext_method params"
                );
                Err(acp::Error::invalid_params().data(serde_json::json!({ "message": error })))
            }
        }
    }
}

/// Master mode entry point.
pub async fn run_master_mode(config: MasterConfig, pipe_name: String) -> Result<()> {
    // Logging is initialized once in `main()`; the WorkerGuard lives there for
    // the whole process so the non-blocking appender flushes on the graceful
    // shutdown path (see the `run_master_loop` shutdown notes below).
    tracing::info!(
        target: "master",
        pipe_name = %pipe_name,
        agent_cmd = %config.agent,
        "=== wta-master starting ==="
    );

    if config.session_management_enabled {
        // Reconciliation is fire-and-forget so slow third-party plugin
        // managers never delay ACP startup. Missing hooks are installed and
        // stale hooks are upgraded; failures remain isolated to session status.
        tokio::task::spawn_blocking(|| {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                crate::agent_hooks_installer::reconcile_agent_hooks(
                    crate::agent_hooks_installer::CliScope::All,
                )
            }));
            match result {
                Ok(outcome) if !outcome.succeeded() => {
                    for failure in outcome.spawn_failures {
                        tracing::warn!(
                            target: "agent_hooks",
                            cli = failure.cli,
                            reason = %failure.reason,
                            "hook reconciliation command failed",
                        );
                    }
                    for cli in outcome.missing {
                        tracing::warn!(
                            target: "agent_hooks",
                            cli,
                            "hooks remain incomplete or stale after reconciliation",
                        );
                    }
                }
                Ok(_) => {}
                Err(panic) => {
                    let msg = panic
                        .downcast_ref::<&'static str>()
                        .copied()
                        .or_else(|| panic.downcast_ref::<String>().map(|s| s.as_str()))
                        .unwrap_or("<non-string panic payload>");
                    tracing::error!(
                        target: "agent_hooks",
                        panic = %msg,
                        "reconcile_agent_hooks panicked; master continues",
                    );
                }
            }
        });
    }

    let local_set = LocalSet::new();
    let result = local_set
        .run_until(async move { run_master_loop(config, pipe_name).await })
        .await;

    // Every master-side failure (named-pipe create/connect, agent CLI spawn,
    // ACP initialize timeout/failure, accept-loop shutdown) funnels through
    // here. Log with target=master so connection failures are always present
    // in wta-main_master*.log, greppable alongside the success-path traces.
    if let Err(err) = &result {
        tracing::error!(target: "master", error = ?err, "wta-master exiting with error");
    }
    result
}

/// Owns a self-relative security descriptor (built from an SDDL string)
/// and the `SECURITY_ATTRIBUTES` that points at it, so the named pipe can
/// be created with a tightened ACL. Frees the descriptor on drop.
///
/// Must outlive every `create_*` call that consumes its `sa_ptr()` — in
/// practice it lives for the whole accept loop (each follow-up pipe
/// instance is created with the same attributes). Do not move it after
/// taking `sa_ptr()`.
struct PipeSecurity {
    sa: windows_sys::Win32::Security::SECURITY_ATTRIBUTES,
    /// The descriptor `sa.lpSecurityDescriptor` aliases. Kept so `Drop`
    /// can `LocalFree` exactly the allocation Windows handed us.
    psd: *mut std::ffi::c_void,
}

impl PipeSecurity {
    fn sa_ptr(&self) -> *mut std::ffi::c_void {
        &self.sa as *const _ as *mut std::ffi::c_void
    }
}

impl Drop for PipeSecurity {
    fn drop(&mut self) {
        if !self.psd.is_null() {
            // LocalFree takes/returns HLOCAL (= *mut c_void); ignore the
            // (null on success) return.
            unsafe {
                windows_sys::Win32::Foundation::LocalFree(self.psd);
            }
        }
    }
}

/// Resolve the current process user's SID as an SDDL string (e.g.
/// `"S-1-5-21-…"`). Returns `None` on any failure so the caller can fall
/// back to the default pipe ACL rather than refuse to start.
fn current_user_sid_string() -> Option<String> {
    use windows_sys::Win32::Foundation::{CloseHandle, LocalFree, HANDLE};
    use windows_sys::Win32::Security::Authorization::ConvertSidToStringSidW;
    use windows_sys::Win32::Security::{GetTokenInformation, TokenUser, TOKEN_QUERY, TOKEN_USER};
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    unsafe {
        let mut token: HANDLE = std::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return None;
        }
        // Size probe (fails with ERROR_INSUFFICIENT_BUFFER, fills `len`).
        let mut len: u32 = 0;
        GetTokenInformation(token, TokenUser, std::ptr::null_mut(), 0, &mut len);
        if len == 0 {
            CloseHandle(token);
            return None;
        }
        let mut buf = vec![0u8; len as usize];
        let ok = GetTokenInformation(
            token,
            TokenUser,
            buf.as_mut_ptr() as *mut std::ffi::c_void,
            len,
            &mut len,
        );
        CloseHandle(token);
        if ok == 0 {
            return None;
        }
        // `buf` is a `Vec<u8>` (alignment 1), but `TOKEN_USER` contains a
        // pointer and so needs pointer alignment — forming
        // `&*(buf.as_ptr() as *const TOKEN_USER)` would create a reference to
        // a potentially-misaligned address, which is UB in Rust. Copy the
        // header out with an unaligned read into a properly-aligned local
        // instead. `token_user.User.Sid` still points *into* `buf` (kept
        // alive until after the conversion below), which is what
        // `ConvertSidToStringSidW` dereferences.
        let token_user = std::ptr::read_unaligned(buf.as_ptr() as *const TOKEN_USER);
        let mut sid_str: *mut u16 = std::ptr::null_mut();
        if ConvertSidToStringSidW(token_user.User.Sid, &mut sid_str) == 0 || sid_str.is_null() {
            return None;
        }
        // Copy out the wide string, then free Windows' allocation.
        let mut n = 0usize;
        while *sid_str.add(n) != 0 {
            n += 1;
        }
        let slice = std::slice::from_raw_parts(sid_str, n);
        let s = String::from_utf16_lossy(slice);
        LocalFree(sid_str as *mut std::ffi::c_void);
        Some(s)
    }
}

/// Build a `PipeSecurity` granting full control only to SYSTEM and the
/// current user (protected DACL → denies other users and, with
/// `reject_remote_clients`, remote connectors), plus a medium-integrity
/// no-write-up mandatory label (blocks lower-integrity / AppContainer
/// same-user code). This is **defense in depth**: it does not separate a
/// same-user, medium-integrity, full-trust process — which is exactly why
/// the master never executes a command string off the pipe
/// (`resolve_agent_selection`) and that, not this ACL, is the real fix.
///
/// Returns `None` (caller falls back to the default ACL) on any failure;
/// hardening should never be the reason the master can't start.
fn build_pipe_security_attributes() -> Option<PipeSecurity> {
    use windows_sys::Win32::Security::Authorization::{
        ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
    };
    use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;

    let user_sid = current_user_sid_string()?;
    // D:P → protected DACL (no inheritance). GA = GENERIC_ALL.
    //   (A;;GA;;;SY)        SYSTEM
    //   (A;;GA;;;<user>)    the current user
    // S:(ML;;NW;;;ME)       mandatory label: Medium IL, no-write-up.
    let sddl = format!("D:P(A;;GA;;;SY)(A;;GA;;;{user_sid})S:(ML;;NW;;;ME)");
    let sddl_w: Vec<u16> = sddl.encode_utf16().chain(std::iter::once(0)).collect();

    let mut psd: *mut std::ffi::c_void = std::ptr::null_mut();
    let ok = unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl_w.as_ptr(),
            SDDL_REVISION_1 as u32,
            &mut psd,
            std::ptr::null_mut(),
        )
    };
    if ok == 0 || psd.is_null() {
        tracing::warn!(
            target: "master",
            "failed to build pipe security descriptor from SDDL; using default ACL"
        );
        return None;
    }

    let sa = SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: psd,
        bInheritHandle: 0,
    };
    Some(PipeSecurity { sa, psd })
}

/// Create one named-pipe server instance, applying `security` when
/// available. Always rejects remote clients. Shared by the first-instance
/// and the follow-up-instance create sites so neither can silently regress
/// to the default ACL.
fn create_master_pipe_instance(
    pipe_name: &str,
    first_instance: bool,
    security: Option<&PipeSecurity>,
) -> std::io::Result<NamedPipeServer> {
    let mut opts = ServerOptions::new();
    opts.first_pipe_instance(first_instance);
    opts.reject_remote_clients(true);
    match security {
        // SAFETY: `sa_ptr()` points at a `SECURITY_ATTRIBUTES` whose
        // descriptor stays valid for the lifetime of `security` (the
        // caller holds it across the whole accept loop).
        Some(sec) => unsafe { opts.create_with_security_attributes_raw(pipe_name, sec.sa_ptr()) },
        None => opts.create(pipe_name),
    }
}

async fn run_master_loop(config: MasterConfig, pipe_name: String) -> Result<()> {
    let shutdown = shutdown::ShutdownSignal::from_environment()?;
    // Best-effort wtcli/COM channel for intellterm.wta/focus_session AND
    // the WT connection_state -> PaneClosed bridge: master demotes F2 rows
    // to Ended on pane-close even when no helper publishes a `PaneClosed`
    // hook (notably Gemini's hard-close, whose SessionEnd hook doesn't run
    // reliably). Event subscription needs the concrete `CliChannel` (the
    // `WtChannel` trait surface doesn't expose event subscription, so bind the
    // concrete channel first, subscribe, then wrap as `dyn WtChannel`.
    //
    // Hook delivery is deliberately NOT a master-startup gate. If COM is
    // temporarily unavailable, agent-pane chat, Autofix, history listing and
    // resume still work; only real-time shell-session status can lag until the
    // listener reconnects. This matches the preexisting product degradation
    // mode instead of turning a session-management enhancement into a global
    // AI-feature outage.
    let wt_cli: Option<Arc<crate::shell::wt_channel::CliChannel>> =
        match crate::shell::wt_channel::CliChannel::connect().await {
            Ok(channel) => Some(Arc::new(channel)),
            Err(error) => {
                tracing::warn!(
                    target: "master",
                    %error,
                    "master WT event channel unavailable; chat remains available but live session status may be stale"
                );
                None
            }
        };
    // Start subscription readiness in the background. `start_reader` keeps
    // retrying after its initial readiness timeout, so master must retain the
    // channel but must not wait up to 15 seconds before accepting helpers.
    let wt_event_rx = wt_cli.as_ref().map(|channel| channel.subscribe_events());
    if let Some(channel) = wt_cli.as_ref() {
        let channel = Arc::clone(channel);
        tokio::task::spawn_local(async move {
            if !channel.start_reader().await {
                tracing::warn!(
                    target: "master",
                    "master WT event listener is still reconnecting; live session status may be stale"
                );
            }
        });
    }
    let wt: Option<Arc<dyn crate::shell::wt_channel::WtChannel>> = wt_cli
        .clone()
        .map(|channel| channel as Arc<dyn crate::shell::wt_channel::WtChannel>);

    // Installed native host agents are warmed after the pipe is ready.
    // Other selections are spawned by `get_or_spawn_agent` on helper demand.
    // `config.agent` / `config.agent_id` remain the fallback for helpers
    // that don't declare an agent.
    // Host-supplied allowlist (GPO-filtered) of agent ids a helper may
    // select. An *absent* flag means "no allowlist; accept any known id"
    // (`None`); a *present* flag is honored fail-closed even when it filters
    // down to nothing (`Some(empty_set)` ⇒ block all) — see
    // `normalize_allowed_agent_ids` for the absent-vs-present-empty split.
    let allowed_agent_ids = normalize_allowed_agent_ids(&config.allowed_agent_ids);
    tracing::info!(
        target: "master",
        allowed_agent_ids = ?allowed_agent_ids,
        default_agent_id = ?config.agent_id,
        "agent allowlist resolved"
    );

    let session_mcp_listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
        .await
        .context("bind master session MCP HTTP endpoint")?;
    let session_mcp_endpoint = format!(
        "http://{}/mcp",
        session_mcp_listener
            .local_addr()
            .context("read master session MCP HTTP endpoint")?
    );
    let native_observation_receiver_generation = match std::env::var("WTA_MASTER_GENERATION") {
        Ok(value) => Some(parse_native_observation_receiver_generation(&value)?),
        Err(std::env::VarError::NotPresent) => None,
        Err(error) => return Err(error).context("read WTA_MASTER_GENERATION"),
    };
    let inner = Arc::new(MasterStateInner {
        startup_registry: crate::agent_lifecycle::StartupRegistry::runtime(),
        native_observation_receiver_generation,
        native_observation_listener_ready: std::sync::atomic::AtomicBool::new(false),
        session_lifecycle_gates: Mutex::new(SessionLifecycleGateTable::default()),
        pending_sidebar_resumes: std::sync::Mutex::new(HashMap::new()),
        session_to_helper: Mutex::new(LiveRouteTable::default()),
        session_mcp_endpoints: session_mcp::Endpoints::new(session_mcp_endpoint),
        session_mcp_capabilities: session_mcp::CapabilityRegistry::default(),
        interactions: Arc::new(std::sync::Mutex::new(InteractionLedger::default())),
        pending_usage: Mutex::new(PendingUsageTable::default()),
        usage_generation: watch::channel(0u64).0,
        registry: crate::session_registry::InMemoryRegistry::shared(),
        session_activation_receipts: Mutex::new(HashMap::new()),
        helper_ext_subscribers: Mutex::new(HashMap::new()),
        agent_authentication: Mutex::new(HashMap::new()),
        wt,
        agents: Mutex::new(HashMap::new()),
        agent_unbound_since: Mutex::new(HashMap::new()),
        history_sources: Mutex::new(HashMap::new()),
        prompted_agent_pane_sessions: Mutex::new(HashMap::new()),
        history_refresh: Arc::new(Mutex::new(())),
        history_discovery_state: std::sync::atomic::AtomicU8::new(0),
        history_discovery_full_requested: std::sync::atomic::AtomicBool::new(false),
        history_discovery_pending_steps: std::sync::atomic::AtomicUsize::new(0),
        history_discovery_errors: Mutex::new(HashMap::new()),
        history_discovery_retries: Mutex::new(HashMap::new()),
        history_queries: Mutex::new(HashMap::new()),
        #[cfg(test)]
        wsl_distro_probe: Mutex::new(None),
        history_status: watch::channel(crate::session_registry::HistoryLoadStatus::Loading.into())
            .0,
        history_status_gate: Mutex::new(()),
        helper_roles: Mutex::new(HashMap::new()),
        custom_model_generations: Mutex::new(HashMap::new()),
        default_agent_cmd: config.agent.clone(),
        default_agent_id: config.agent_id.clone(),
        custom_agent_commands: Mutex::new(CustomAcpCatalog::default()),
        allowed_agent_ids,
        helper_meta: Mutex::new(HashMap::new()),
        tab_ownership_gate: Mutex::new(()),
        connected_helpers: Mutex::new(HashSet::new()),
        all_retirement_fence: Mutex::new(AllRetirementFence::default()),
        tab_retirement_fences: Mutex::new(HashMap::new()),
        tab_retirement_rekeys: Mutex::new(HashMap::new()),
        unresolved_owner_retirements: Mutex::new(HashMap::new()),
        pending_session_helpers: Mutex::new(HashMap::new()),
        pending_session_mcp: Mutex::new(HashMap::new()),
        closing_session_helpers: Mutex::new(HashSet::new()),
        destructive_session_helpers: Mutex::new(HashSet::new()),
        active_retirement_helpers: Mutex::new(HashSet::new()),
        closing_session_results: Mutex::new(HashMap::new()),
        session_transaction_changed: tokio::sync::Notify::new(),
        retirement_operations: Mutex::new(HashMap::new()),
        #[cfg(test)]
        retirement_completion_tx: Mutex::new(None),
        #[cfg(test)]
        retirement_pending_timeout: SESSION_CLOSE_TIMEOUT,
        #[cfg(test)]
        disconnect_orphan_publication_pause: Mutex::new(None),
        #[cfg(test)]
        reap_agent_orphan_cleanup_pause: Mutex::new(None),
        #[cfg(test)]
        deferred_retirement_cleanup_complete: tokio::sync::Notify::new(),
        hook_owned: Mutex::new(HashSet::new()),
        born_bound: Mutex::new(HashSet::new()),
        orphaned_sessions: Mutex::new(HashMap::new()),
        retired_agent_cells: std::sync::Mutex::new(Vec::new()),
        orphaned_tabs: Mutex::new(HashMap::new()),
    });
    {
        let session_mcp_state = Arc::clone(&inner);
        tokio::task::spawn_local(async move {
            if let Err(error) = session_mcp::run(session_mcp_listener, session_mcp_state).await {
                tracing::error!(
                    target: "session_mcp",
                    error = %format!("{error:#}"),
                    "master session MCP HTTP endpoint stopped"
                );
            }
        });
    }

    // ── Hookless Class-B session watcher ──────────────────────────────
    // A blocking `notify` watcher runs on its own OS thread; a bridge thread
    // forwards emitted events into this LocalSet via a tokio channel, where
    // they're applied to master's registry (same reducer as session_hook).
    {
        let (sync_tx, sync_rx) = std::sync::mpsc::channel::<crate::session_watcher::Emitted>();
        if let Err(err) = std::thread::Builder::new()
            .name("wta-session-watch".into())
            .spawn(move || {
                if let Err(err) = crate::session_watcher::watch(sync_tx) {
                    tracing::warn!(target: "session_watcher", error = %err, "watcher exited");
                }
            })
        {
            tracing::warn!(
                target: "session_watcher",
                error = %err,
                "failed to spawn session-watch thread; hookless fallback disabled"
            );
        }

        let (async_tx, mut async_rx) =
            tokio::sync::mpsc::unbounded_channel::<crate::session_watcher::Emitted>();
        if let Err(err) = std::thread::Builder::new()
            .name("wta-session-watch-bridge".into())
            .spawn(move || {
                for emitted in sync_rx {
                    if async_tx.send(emitted).is_err() {
                        break;
                    }
                }
            })
        {
            tracing::warn!(
                target: "session_watcher",
                error = %err,
                "failed to spawn session-watch bridge thread; watcher events will not reach master"
            );
        }

        let inner_for_watch = Arc::clone(&inner);
        tokio::task::spawn_local(async move {
            while let Some(emitted) = async_rx.recv().await {
                apply_watcher_event(&inner_for_watch, emitted).await;
            }
        });
    }

    // Route hooks and shell prompts in COM order. Helper-originated lifecycle
    // reports remain a fallback, but can arrive before a queued COM birth.
    if let Some(mut rx) = wt_event_rx {
        let inner_for_wt = Arc::clone(&inner);
        tokio::task::spawn_local(async move {
            tracing::info!(
                target: "master_wt_event",
                "master WT event subscriber task started"
            );
            while let Some(event_json) = rx.recv().await {
                handle_master_wt_event(&inner_for_wt, event_json).await;
            }
            tracing::warn!(
                target: "master_wt_event",
                "master WT event subscriber channel closed"
            );
        });
    }

    // Open the named pipe before warming host agents, so startup discovery
    // cannot delay helper connections. An individual agent CLI dying is handled by its reaper
    // (`spawn_one_agent`) — it removes that agent from the pool but the
    // master stays alive so sibling tabs on OTHER agents keep working.
    // Host shutdown or a fatal pipe error returns from this loop. SharedWta on the
    // C++ side owns the process-scoped service lifetime and job object.
    // Tighten the pipe ACL (defense in depth — see
    // `build_pipe_security_attributes`). Held for the whole accept loop so
    // every follow-up instance inherits the same attributes; `None` means
    // we couldn't build it and fall back to the default ACL.
    let pipe_security = build_pipe_security_attributes();
    if pipe_security.is_none() {
        tracing::warn!(
            target: "master",
            "named pipe uses default ACL (hardened SD unavailable)"
        );
    }
    let mut server = create_master_pipe_instance(&pipe_name, true, pipe_security.as_ref())
        .with_context(|| format!("failed to create named pipe '{pipe_name}'"))?;
    tracing::info!(
        target: "master",
        pipe_name = %pipe_name,
        secured = pipe_security.is_some(),
        "named pipe listening; awaiting helper connections"
    );
    tracing::info!(target: "master_history", "starting host agent discovery at master startup");
    request_host_history_refresh(&inner);
    start_history_refresh_loop(&inner);

    let mut next_helper_id: u64 = 1;
    // Cheap monotonic counter for tracking concurrent helper count.
    // Both connect and disconnect log it, so a single grep on
    // "live_helpers=" reconstructs the timeline.
    let live_helpers = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let shutdown_requested = async {
        match &shutdown {
            Some(signal) => signal.requested().await,
            None => std::future::pending().await,
        }
    };
    tokio::pin!(shutdown_requested);
    loop {
        tokio::select! {
            biased;
            _ = &mut shutdown_requested => {
                drop(server);
                shutdown_master(&inner).await;
                return Ok(());
            }
            connected = server.connect() => {
                connected.with_context(|| format!("named pipe connect on '{pipe_name}'"))?;
            }
        }

        let helper_id = HelperId(next_helper_id);
        next_helper_id = next_helper_id.wrapping_add(1);
        let live = live_helpers.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
        tracing::info!(
            target: "master",
            helper_id = ?helper_id,
            live_helpers = live,
            "helper pipe connected, dispatching to serve_helper"
        );

        // Replace the connected instance with a fresh one so the next
        // helper can connect concurrently.
        let connected = std::mem::replace(
            &mut server,
            create_master_pipe_instance(&pipe_name, false, pipe_security.as_ref()).with_context(
                || format!("failed to create follow-up pipe instance for '{pipe_name}'"),
            )?,
        );

        let inner = Arc::clone(&inner);
        let live_helpers = Arc::clone(&live_helpers);
        tokio::task::spawn_local(async move {
            let result = serve_helper(helper_id, connected, inner).await;
            let live = live_helpers.fetch_sub(1, std::sync::atomic::Ordering::SeqCst) - 1;
            match result {
                Err(err) => tracing::warn!(
                    target: "master",
                    helper_id = ?helper_id,
                    live_helpers = live,
                    error = %err,
                    "helper connection task exited with error"
                ),
                Ok(()) => tracing::info!(
                    target: "master",
                    helper_id = ?helper_id,
                    live_helpers = live,
                    "helper connection task exited cleanly"
                ),
            }
        });
    }
}

async fn shutdown_master(state: &Arc<MasterStateInner>) {
    const CLEANUP_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);
    tracing::info!(target: "master", "Terminal requested master service shutdown");
    let agents: Vec<_> = state
        .agents
        .lock()
        .await
        .values()
        .filter_map(|cell| cell.get().cloned())
        .collect();
    let history_sources: Vec<_> = state
        .history_sources
        .lock()
        .await
        .values()
        .cloned()
        .collect();
    let sessions: Vec<_> = state
        .session_to_helper
        .lock()
        .await
        .iter()
        .filter_map(|(id, route)| {
            agents
                .iter()
                .find(|agent| agent.instance_id == route.agent_instance_id)
                .map(|agent| (id.clone(), route.helper_id, Arc::clone(agent)))
        })
        .collect();
    let cleanup = async {
        futures::future::join_all(sessions.iter().map(|(id, helper, agent)| async move {
            if let Err(error) =
                close_and_retire_replaced_session(state, *helper, agent, id, CLEANUP_TIMEOUT).await
            {
                tracing::warn!(target: "master", %error, "session cleanup failed during service shutdown");
            }
        }))
        .await;
        // Mark and cancel every agent and shared history source BEFORE waiting
        // on any `gate` lock; otherwise an in-flight source poll holding a
        // shared gate stalls agent cleanup until `CLEANUP_TIMEOUT` and skips
        // source `query.stop()`.
        let retired_agents = futures::future::join_all(agents.iter().map(|agent| async move {
            (
                agent,
                mark_history_refresh_retired(&agent.history_refresh).await,
            )
        }))
        .await;
        let retired_sources =
            futures::future::join_all(history_sources.iter().map(|source| async move {
                (
                    source,
                    mark_history_refresh_retired(&source.history_refresh).await,
                )
            }))
            .await;
        let agent_cleanup = futures::future::join_all(retired_agents.into_iter().filter_map(
            |(agent, first_retirement)| {
                first_retirement.then(|| {
                    retire_history_refresh_after_mark(&agent.history_refresh, agent.instance_id)
                })
            },
        ));
        let source_cleanup = futures::future::join_all(retired_sources.into_iter().filter_map(
            |(source, first_retirement)| {
                first_retirement.then(|| {
                    retire_history_refresh_after_mark(&source.history_refresh, source.source_id)
                })
            },
        ));
        futures::future::join(agent_cleanup, source_cleanup).await;
    };
    if tokio::time::timeout(CLEANUP_TIMEOUT, cleanup)
        .await
        .is_err()
    {
        tracing::warn!(target: "master", "service cleanup deadline reached; closing owned transports");
    }
    for agent in agents {
        agent.history_refresh.cancelled.cancel();
        agent.conn.shutdown();
    }
    for source in history_sources {
        source.history_refresh.cancelled.cancel();
    }
}

/// Normalize the host-supplied `--allowed-agent-ids` argv into the
/// allowlist [`resolve_agent_selection`] consumes, keying the result on
/// whether the host supplied the flag **at all**:
///
/// * **Flag absent** (clap produced an empty argv) ⇒ `None`: "no host
///   policy" — manual runs / older hosts. [`resolve_agent_selection`]
///   then accepts any *known* agent id.
/// * **Flag present** (any argv, even `--allowed-agent-ids ""`) ⇒
///   `Some(set)`: the host expressed a policy, so honor it **fail-closed**.
///   Each entry is trimmed + lowercased; blanks and unknown/custom ids are
///   dropped (the allowlist is "known ids only" — [`resolve_agent_selection`]
///   additionally requires [`agent_registry::is_known_id`], so keeping inert
///   entries would just mislead policy debugging). The surviving set may be
///   **empty**, which blocks every helper-selected id (all tabs fall back to
///   the trusted default) — *not* a silent widening back to "accept any
///   known id".
///
/// Distinguishing absence from a present-but-empty value matters because the
/// safe default for a policy boundary is fail-closed: a host that supplies an
/// empty/all-filtered list (e.g. GPO filtered every built-in agent out) should
/// block, not implicitly allow. This is reached in real launches: when an
/// `AllowedAgents` policy filters the built-in ACP set to empty, Terminal
/// (`TerminalPage::_BuildSharedWtaExtraArgs`) intentionally emits the combined
/// token `--allowed-agent-ids=` (clap parses it to `[""]`) so the master stays
/// fail-closed instead of reading an absent flag as "no policy". It is also
/// reachable from an explicit manual invocation. (Terminal sends the value
/// attached via `=` rather than as its own argv token because the command-line
/// builder drops empty args.)
fn normalize_allowed_agent_ids(raw: &[String]) -> Option<std::collections::HashSet<String>> {
    // Flag entirely absent ⇒ no host policy. (clap's `Vec<String>` is empty
    // when `--allowed-agent-ids` was not passed; `--allowed-agent-ids ""`
    // instead yields `[""]`, a non-empty argv, which is treated as "present".)
    if raw.is_empty() {
        return None;
    }
    let set: std::collections::HashSet<String> = raw
        .iter()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .filter(|s| crate::agent_registry::is_known_id(s))
        .collect();
    // The flag WAS supplied — return `Some` even when the set is empty, so the
    // policy is honored fail-closed (block all) rather than collapsing back to
    // the no-policy `None`.
    Some(set)
}

#[derive(Clone, Copy)]
enum HelperInitializeFailure {
    ProviderResolution,
    AgentStartup,
}

fn helper_initialize_error(
    failure: HelperInitializeFailure,
    internal_error: &anyhow::Error,
) -> acp::Error {
    let detail = match failure {
        HelperInitializeFailure::ProviderResolution => {
            "Unable to load the selected model provider. Review it in Settings and try again."
        }
        HelperInitializeFailure::AgentStartup => {
            "Unable to start the selected AI agent. Verify the agent installation and model provider settings, then try again."
        }
    };
    let data = match failure {
        HelperInitializeFailure::ProviderResolution => serde_json::json!(detail),
        HelperInitializeFailure::AgentStartup => serde_json::json!({
            "message": detail,
            "startup": crate::agent_lifecycle::StartupFailure::from_error(
                internal_error,
                0,
                None,
                false,
            )
        }),
    };
    acp::Error::new(-32603, detail).data(data)
}

/// Decide which agent command the master will spawn for a helper, given
/// what the helper declared in `_meta.wta` and the master's trusted
/// defaults / GPO allowlist.
///
/// **Security invariant:** the returned command is always master-derived
/// — either reconstructed from a *known, allowed* agent id via
/// [`agent_registry::build_acp_command`], or the trusted `--agent`
/// default. A command string arriving over the pipe (`wta_meta.agent_cmd`)
/// is never returned and never executed; any same-user process that
/// connects to the pipe therefore cannot drive arbitrary process
/// creation by choosing the command line — only by selecting among the
/// host-approved agent ids.
///
/// The returned id is passed on to `spawn_one_agent` so the per-session
/// `cli_source` is stamped correctly; `None` lets it be inferred from the
/// command line. The explicit-selection status keeps rejected helper metadata
/// from influencing provider resolution after fallback.
///
/// Fallback to the default happens when the helper declared no id, an
/// *unknown* id (not in [`agent_registry::KNOWN_AGENTS`] — e.g. a
/// `custom:` agent, which the global default already covers), or an id
/// the host's GPO allowlist excludes.
/// Malformed explicit WSL source metadata is rejected before any fallback.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ExplicitAgentSelection {
    ImplicitDefault,
    Accepted,
    Rejected,
}

struct ResolvedAgentSelection {
    command: String,
    agent_id: Option<String>,
    source: crate::agent_source::AgentSource,
    explicit_selection: ExplicitAgentSelection,
}

fn resolve_agent_selection(
    default_cmd: &str,
    default_id: Option<&str>,
    allowed_ids: Option<&std::collections::HashSet<String>>,
    requested_id: Option<&str>,
    requested_model: Option<&str>,
    requested_source: Option<&str>,
    requested_wsl_distro: Option<&str>,
    helper_id: HelperId,
) -> acp::Result<ResolvedAgentSelection> {
    let source =
        crate::agent_source::AgentSource::from_wire(requested_source, requested_wsl_distro)
            .map_err(|error| {
                tracing::warn!(
                    target: "master",
                    helper_id = ?helper_id,
                    %error,
                    "rejecting invalid helper execution source"
                );
                acp::Error::invalid_params().data(error.to_string())
            })?;
    let requested = requested_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase);

    if let Some(id) = requested.as_deref() {
        // Membership test against KNOWN_AGENTS — NOT a comparison against
        // DEFAULT_PROFILE.id, which would treat the default agent as
        // "unknown" (and drop model folding) the day the default profile's
        // id becomes a real, selectable agent id.
        let known = crate::agent_registry::is_known_id(id);
        // `None` allowlist = no host policy supplied (manual run / older
        // host) → trust any known id. `Some(set)` = honor only listed ids.
        let allowed = allowed_ids.map_or(true, |set| set.contains(id));

        if known && allowed {
            let model = requested_model.map(str::trim).filter(|s| !s.is_empty());
            let launch_model =
                model.filter(|_| !crate::agent_registry::supports_live_model_switch(id));
            let cmd =
                crate::agent_registry::build_acp_command_for_source(id, launch_model, &source);
            return Ok(ResolvedAgentSelection {
                command: cmd,
                agent_id: Some(id.to_string()),
                source,
                explicit_selection: ExplicitAgentSelection::Accepted,
            });
        }

        // A real selection we refused — surface why, then fall back.
        tracing::warn!(
            target: "master",
            helper_id = ?helper_id,
            requested_agent_id = %id,
            known,
            allowed,
            "helper requested an unknown or GPO-blocked agent id; \
             falling back to the trusted default agent"
        );
    }

    Ok(ResolvedAgentSelection {
        command: default_cmd.to_string(),
        agent_id: default_id.map(str::to_string),
        source: crate::agent_source::AgentSource::Host,
        explicit_selection: if requested.is_some() {
            ExplicitAgentSelection::Rejected
        } else {
            ExplicitAgentSelection::ImplicitDefault
        },
    })
}

async fn resolve_provider_binding(
    state: &MasterStateInner,
    agent_id: Option<&str>,
    source: &crate::agent_source::AgentSource,
    requested_binding: Option<&str>,
    explicit_selection: ExplicitAgentSelection,
) -> Result<ProviderBinding> {
    if explicit_selection == ExplicitAgentSelection::Rejected {
        return Ok(ProviderBinding::Native);
    }

    let Some(requested_binding) = requested_binding
        .map(str::trim)
        .filter(|value| !value.is_empty())
    else {
        return Ok(ProviderBinding::LegacyEnvironment);
    };
    if !matches!(source, crate::agent_source::AgentSource::Host)
        || requested_binding.eq_ignore_ascii_case("default")
    {
        return Ok(ProviderBinding::Native);
    }

    let agent_id = agent_id.context("custom model binding requires a known agent")?;
    if crate::agent_registry::lookup_profile_by_id(agent_id).byok_mode
        == crate::agent_registry::ByokMode::Unsupported
    {
        tracing::warn!(
            target: "master",
            agent_id,
            "ignoring custom model binding for an agent without BYOK support"
        );
        return Ok(ProviderBinding::Native);
    }

    let wt = state
        .wt
        .as_ref()
        .context("Terminal settings are unavailable for custom model resolution")?;
    let settings = wt
        .request("get_settings", serde_json::Value::Null)
        .await
        .context("failed to read Terminal settings for custom model resolution")?;
    let config = crate::custom_model_provider::Config::from_settings(&settings, requested_binding)?;

    let mut generations = state.custom_model_generations.lock().await;
    let generation =
        update_custom_model_generation(&mut generations, requested_binding, config.clone())?;

    Ok(ProviderBinding::Custom {
        selection_id: requested_binding.to_string(),
        generation,
        config,
    })
}

fn update_custom_model_generation(
    generations: &mut HashMap<String, CustomModelGeneration>,
    selection_id: &str,
    config: crate::custom_model_provider::Config,
) -> Result<u64> {
    let generation = match generations.get_mut(selection_id) {
        Some(current) if current.config == config => current.generation,
        Some(current) => {
            current.generation = current
                .generation
                .checked_add(1)
                .context("custom model provider generation exhausted")?;
            current.config = config.clone();
            current.generation
        }
        None => {
            generations.insert(
                selection_id.to_string(),
                CustomModelGeneration {
                    config,
                    generation: 1,
                },
            );
            1
        }
    };
    Ok(generation)
}

/// Get the agent CLI for `agent_cmd`, spawning + initializing it on
/// first use and reusing it thereafter. Two helpers racing the same
/// new agent serialize on the per-key `OnceCell`; helpers for different
/// agents spawn in parallel because the outer map lock is held only
/// long enough to get/insert the cell, never across the spawn.
#[derive(Debug)]
struct RetiredAgentCell;

impl std::fmt::Display for RetiredAgentCell {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("agent-pool generation was retired")
    }
}

impl std::error::Error for RetiredAgentCell {}

fn retired_agent_cells(state: &MasterStateInner) -> std::sync::MutexGuard<'_, Vec<WeakAgentCell>> {
    state
        .retired_agent_cells
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn agent_cell_is_retired(state: &MasterStateInner, cell: &AgentCell) -> bool {
    let mut retired = retired_agent_cells(state);
    retired.retain(|candidate| candidate.strong_count() > 0);
    let cell = Arc::downgrade(cell);
    retired
        .iter()
        .any(|candidate| Weak::ptr_eq(candidate, &cell))
}

fn retire_agent_cell(state: &MasterStateInner, cell: &AgentCell) {
    let mut retired = retired_agent_cells(state);
    retired.retain(|candidate| candidate.strong_count() > 0);
    let cell = Arc::downgrade(cell);
    if !retired
        .iter()
        .any(|candidate| Weak::ptr_eq(candidate, &cell))
    {
        retired.push(cell);
    }
}

struct AgentInitializationRetirement<'a> {
    state: &'a MasterStateInner,
    cell: AgentCell,
    armed: bool,
}

impl<'a> AgentInitializationRetirement<'a> {
    fn new(state: &'a MasterStateInner, cell: AgentCell) -> Self {
        Self {
            state,
            cell,
            armed: true,
        }
    }

    fn retire(&mut self) {
        if self.armed {
            retire_agent_cell(self.state, &self.cell);
            self.armed = false;
        }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for AgentInitializationRetirement<'_> {
    fn drop(&mut self) {
        self.retire();
    }
}

async fn agent_cell_is_current(
    state: &MasterStateInner,
    key: &AgentCmdKey,
    cell: &AgentCell,
) -> bool {
    !agent_cell_is_retired(state, cell)
        && state
            .agents
            .lock()
            .await
            .get(key)
            .is_some_and(|current| Arc::ptr_eq(current, cell))
}

async fn remove_agent_cell_if_current(
    state: &MasterStateInner,
    key: &AgentCmdKey,
    cell: &AgentCell,
) -> bool {
    let mut agents = state.agents.lock().await;
    if agents
        .get(key)
        .is_some_and(|current| Arc::ptr_eq(current, cell))
    {
        agents.remove(key);
        true
    } else {
        false
    }
}

#[cfg(test)]
async fn acquire_agent_from_pool<F, Fut>(
    state: &Arc<MasterStateInner>,
    key: &AgentCmdKey,
    initialize: F,
) -> Result<Arc<AgentCli>>
where
    F: FnMut(AgentCell) -> Fut,
    Fut: Future<Output = Result<Arc<AgentCli>>>,
{
    acquire_agent_from_pool_with_admission(state, key, key, initialize).await
}

async fn acquire_agent_from_pool_with_admission<F, Fut>(
    state: &Arc<MasterStateInner>,
    key: &AgentCmdKey,
    admission_key: &str,
    mut initialize: F,
) -> Result<Arc<AgentCli>>
where
    F: FnMut(AgentCell) -> Fut,
    Fut: Future<Output = Result<Arc<AgentCli>>>,
{
    loop {
        let cell = {
            let mut agents = state.agents.lock().await;
            if agents
                .get(key)
                .is_some_and(|cell| agent_cell_is_retired(state, cell))
            {
                agents.remove(key);
            }
            Arc::clone(
                agents
                    .entry(key.clone())
                    .or_insert_with(|| Arc::new(tokio::sync::OnceCell::new())),
            )
        };

        let initialized = cell
            .get_or_try_init(|| async {
                // A failed initializer retires its cell before waking waiters.
                // Waiters that captured that cell must join the replacement
                // generation instead of starting another process in the stale
                // cell where the old process's reaper can still reach it.
                if !agent_cell_is_current(state, key, &cell).await {
                    return Err(anyhow!(RetiredAgentCell));
                }

                let mut retirement = AgentInitializationRetirement::new(state, Arc::clone(&cell));
                let mut startup = state.startup_registry.lock(admission_key).await?;
                if !agent_cell_is_current(state, key, &cell).await {
                    return Err(anyhow!(RetiredAgentCell));
                }
                let result = match startup.begin() {
                    Ok(()) => match initialize(Arc::clone(&cell)).await {
                        Ok(agent) => {
                            startup.succeeded();
                            Ok(agent)
                        }
                        Err(error) => Err(startup.failed(error)),
                    },
                    Err(error) => Err(error),
                };
                match result {
                    Ok(agent) => {
                        retirement.disarm();
                        Ok(agent)
                    }
                    Err(error) => {
                        retirement.retire();
                        remove_agent_cell_if_current(state, key, &cell).await;
                        Err(error)
                    }
                }
            })
            .await;

        match initialized {
            Ok(agent) => {
                {
                    let agents = state.agents.lock().await;
                    if !agent_cell_is_retired(state, &cell)
                        && agents
                            .get(key)
                            .is_some_and(|current| Arc::ptr_eq(current, &cell))
                    {
                        let should_poll = agent
                            .cached_init_resp
                            .agent_capabilities
                            .session_capabilities
                            .list
                            .is_some();
                        drop(agents);
                        if should_poll {
                            let shared_source = state
                                .history_sources
                                .lock()
                                .await
                                .get(&agent.cmd_key)
                                .cloned()
                                .filter(|source| {
                                    !source
                                        .history_refresh
                                        .retired
                                        .load(std::sync::atomic::Ordering::Acquire)
                                });
                            if let Some(source) = shared_source {
                                if source
                                    .history_refresh
                                    .generation
                                    .load(std::sync::atomic::Ordering::Acquire)
                                    == 0
                                {
                                    start_history_source_worker(state, &source);
                                }
                            } else if agent
                                .history_refresh
                                .generation
                                .load(std::sync::atomic::Ordering::Acquire)
                                == 0
                            {
                                let warm_source_already_succeeded = if agent
                                    .cmd_key
                                    .starts_with("model:")
                                {
                                    let matching_warm: Vec<_> = state
                                        .history_sources
                                        .lock()
                                        .await
                                        .values()
                                        .filter(|source| {
                                            !source
                                                .history_refresh
                                                .retired
                                                .load(std::sync::atomic::Ordering::Acquire)
                                                && source
                                                    .resolved_agent_id
                                                    .eq_ignore_ascii_case(&agent.resolved_agent_id)
                                                && source.source == agent.source
                                                && source
                                                    .history_refresh
                                                    .supports_list
                                                    .load(std::sync::atomic::Ordering::Acquire)
                                                && source
                                                    .history_refresh
                                                    .generation
                                                    .load(std::sync::atomic::Ordering::Acquire)
                                                    > 0
                                        })
                                        .cloned()
                                        .collect();
                                    let mut ok = false;
                                    for source in matching_warm {
                                        if source.history_refresh.failure.lock().await.is_none() {
                                            ok = true;
                                            break;
                                        }
                                    }
                                    ok
                                } else {
                                    false
                                };
                                if !warm_source_already_succeeded {
                                    start_agent_history_worker(state, agent);
                                }
                            }
                        }
                        return Ok(Arc::clone(agent));
                    }
                }
                // The process initialized after its generation was retired.
                // Do not leave an untracked provider running outside the pool.
                agent.conn.shutdown();
                if mark_history_refresh_retired(&agent.history_refresh).await {
                    let agent = Arc::clone(agent);
                    tokio::spawn(async move {
                        retire_history_refresh_after_mark(
                            &agent.history_refresh,
                            agent.instance_id,
                        )
                        .await;
                    });
                }
            }
            Err(error) if error.is::<RetiredAgentCell>() => {}
            Err(error) => return Err(error),
        }
    }
}

async fn get_or_spawn_agent(
    state: &Arc<MasterStateInner>,
    agent_cmd: &str,
    agent_id: Option<&str>,
    source: &crate::agent_source::AgentSource,
    command_intent: CommandIntent,
    provider_binding: ProviderBinding,
    supplied_cloud_models: Vec<crate::app::AcpModelInfo>,
) -> Result<Arc<AgentCli>> {
    let key = command_intent.scope_key(
        agent_cmd_key_with_provider(agent_cmd, agent_id, source, &provider_binding),
        agent_id,
    );
    let admission_key = command_intent.scope_key(
        agent_admission_key_with_provider(agent_cmd, agent_id, source, &provider_binding),
        agent_id,
    );
    let initialization_key = key.clone();
    let agent = acquire_agent_from_pool_with_admission(state, &key, &admission_key, move |cell| {
        let key = initialization_key.clone();
        let provider_binding = provider_binding.clone();
        let supplied_cloud_models = supplied_cloud_models.clone();
        async move {
            spawn_one_agent(
                state,
                &cell,
                &key,
                agent_cmd,
                agent_id,
                source,
                command_intent,
                &provider_binding,
                supplied_cloud_models,
            )
            .await
        }
    })
    .await?;
    Ok(agent)
}

async fn sync_history_source_on_chat_agent_spawn(
    state: &Arc<MasterStateInner>,
    key: &str,
    agent: &Arc<AgentCli>,
) {
    use std::sync::atomic::Ordering;
    if key.starts_with("model:") {
        return;
    }
    let shared_source = state
        .history_sources
        .lock()
        .await
        .get(key)
        .cloned()
        .filter(|source| !source.history_refresh.retired.load(Ordering::Acquire));
    let Some(source) = shared_source else {
        return;
    };
    if agent
        .cached_init_resp
        .agent_capabilities
        .session_capabilities
        .list
        .is_some()
    {
        source
            .history_refresh
            .supports_list
            .store(true, Ordering::Release);
        if source.history_refresh.generation.load(Ordering::Acquire) == 0 {
            start_history_source_worker(state, &source);
        } else if source.history_refresh.failure.lock().await.is_some() {
            request_history_source_refresh(state, &source);
        }
        return;
    }

    source
        .history_refresh
        .supports_list
        .store(false, Ordering::Release);
    *source.history_refresh.failure.lock().await = None;
    state.history_discovery_errors.lock().await.remove(key);
    state.history_discovery_retries.lock().await.remove(key);
    if update_history_sync_status(state).await {
        broadcast_ext_to_helpers(
            state,
            crate::session_registry::build_sessions_changed_notification(),
        )
        .await;
    }
}

/// Spawn one agent CLI subprocess, wire master as its ACP client, run
/// the startup `initialize` round trip, and install per-CLI reapers.
/// Unlike the old single-agent master, an agent CLI death here only
/// removes that agent from the pool — the master process survives so
/// other tabs' agents keep running.
/// How many captured stderr lines to fold into a startup-failure error.
/// Bounded so a chatty CLI can't turn a pane's error banner into a wall of
/// text; the full capture is always in the log.
const STARTUP_STDERR_IN_ERROR: usize = 4;

/// Name the agent in a startup-failure message, including WHERE it runs.
///
/// The command alone is ambiguous: `copilot --acp --stdio` is the spelling for
/// the host CLI *and* for the CLI inside every WSL distro, so a bare command
/// sends the user debugging the wrong machine.
fn describe_agent_target(agent_cmd: &str, source: &crate::agent_source::AgentSource) -> String {
    match source {
        crate::agent_source::AgentSource::Host => format!("'{agent_cmd}'"),
        crate::agent_source::AgentSource::Wsl { distro } => {
            format!("'{agent_cmd}' (WSL {distro})")
        }
    }
}

/// Fold captured startup stderr into an error message, or return empty when
/// the CLI died silently.
///
/// This is the difference between a user seeing the transport symptom
/// ("response to `initialize` never received: oneshot canceled") and the
/// actual cause ("cannot preserve mount namespace ... Invalid argument").
fn format_startup_stderr(lines: &[String]) -> String {
    if lines.is_empty() {
        return String::new();
    }
    let shown = lines.len().min(STARTUP_STDERR_IN_ERROR);
    let mut out = String::new();
    for line in &lines[lines.len() - shown..] {
        out.push_str("\n  agent stderr: ");
        out.push_str(line);
    }
    if lines.len() > shown {
        out.push_str(&format!(
            "\n  ({} earlier stderr line(s) in the master log)",
            lines.len() - shown
        ));
    }
    out
}

async fn initialize_agent(
    connection: &conn::ClientLink,
) -> std::result::Result<
    acp::Result<acp::schema::v1::InitializeResponse>,
    tokio::time::error::Elapsed,
> {
    tokio::time::timeout(
        std::time::Duration::from_secs(AGENT_INITIALIZE_TIMEOUT_SECS),
        connection.initialize(
            acp::schema::v1::InitializeRequest::new(acp::schema::ProtocolVersion::V1)
                .client_capabilities(acp::schema::v1::ClientCapabilities::new().terminal(true))
                .client_info(
                    acp::schema::v1::Implementation::new("wta-master", env!("CARGO_PKG_VERSION"))
                        .title("Windows Terminal Agent (master)"),
                ),
        ),
    )
    .await
}

async fn wait_for_agent_exit(
    state: &MasterStateInner,
    key: &AgentCmdKey,
    admission_key: &str,
    child: &mut crate::protocol::acp::process::AgentProcess,
) -> Result<std::process::ExitStatus> {
    // Lease only retirement, not a healthy process's lifetime. Cleanup must
    // still reclaim our owned process if the admission lease is unavailable.
    let exited = child.wait_for_exit_or_stop().await;
    let startup = state.startup_registry.lock(admission_key).await;
    let status = match exited {
        Ok(_) => child.wait().await,
        Err(error) => {
            let cleanup = child.terminate().await;
            Err(cleanup.err().unwrap_or(error))
        }
    };
    match startup {
        Ok(startup) => match status {
            Ok(status) => Ok(status),
            Err(error) => {
                let failure = startup.failed(
                    error
                        .context("ACP runtime cleanup failed")
                        .context(crate::agent_lifecycle::StartupPhase::Cleanup),
                );
                tracing::error!(target: "master", agent = %key, %failure,
                    "replacement blocked after unconfirmed ACP cleanup");
                Err(failure)
            }
        },
        Err(error) => {
            tracing::error!(target: "master", agent = %key, %error,
                "failed to acquire runtime cleanup admission");
            Err(status.err().unwrap_or(error))
        }
    }
}

struct AgentColdStartTelemetry<'a> {
    agent_id: &'a str,
    source: &'static str,
    started: std::time::Instant,
}

impl AgentColdStartTelemetry<'_> {
    fn complete(&self, failure: Option<ColdStartFailureKind>) {
        crate::telemetry::log_agent_cold_start_complete(
            self.agent_id,
            self.source,
            self.started.elapsed().as_secs_f64() * 1000.0,
            failure,
        );
    }

    async fn failed<T>(
        &self,
        failure: ColdStartFailureKind,
        cleanup: impl Future<Output = Result<T>>,
    ) -> Result<T> {
        let result = cleanup.await;
        self.complete(Some(if result.is_err() {
            ColdStartFailureKind::CleanupFailed
        } else {
            failure
        }));
        result
    }

    async fn take_stdout(
        &self,
        child: &mut crate::protocol::acp::process::AgentProcess,
    ) -> Result<tokio::io::BufReader<tokio::process::ChildStdout>> {
        match child.take_stdout().await {
            Ok(stdout) => Ok(stdout),
            Err(error) => {
                let cleanup = self
                    .failed(ColdStartFailureKind::TransportFailed, child.terminate())
                    .await;
                Err(cleanup.err().unwrap_or(error))
            }
        }
    }
}

async fn spawn_one_agent(
    state: &Arc<MasterStateInner>,
    cell: &AgentCell,
    key: &AgentCmdKey,
    agent_cmd: &str,
    agent_id: Option<&str>,
    source: &crate::agent_source::AgentSource,
    command_intent: CommandIntent,
    provider_binding: &ProviderBinding,
    supplied_cloud_models: Vec<crate::app::AcpModelInfo>,
) -> Result<Arc<AgentCli>> {
    let cold_start_started = std::time::Instant::now();
    let instance_id = AgentInstanceId::new_v4();
    let resolved_agent_id = agent_id
        .map(str::to_string)
        .unwrap_or_else(|| crate::agent_registry::resolve_agent_id_from_cmd(agent_cmd).to_string());
    let source_kind = match source {
        crate::agent_source::AgentSource::Host => "Host",
        crate::agent_source::AgentSource::Wsl { .. } => "Wsl",
    };
    let cold_start = AgentColdStartTelemetry {
        agent_id: &resolved_agent_id,
        source: source_kind,
        started: cold_start_started,
    };
    let telemetry_model_source =
        provider_binding.telemetry_model_source(&resolved_agent_id, source);
    let prepared = match crate::agent_lifecycle::providers::prepare(
        agent_cmd,
        agent_id,
        source,
        command_intent,
    )
    .await
    {
        Ok(prepared) => prepared,
        Err(error) => {
            cold_start.complete(Some(ColdStartFailureKind::DependencyInstallFailed));
            return Err(error).context(crate::agent_lifecycle::StartupPhase::Preparation);
        }
    };
    let startup_error = |error: anyhow::Error, phase| {
        let error = error.context(phase);
        if prepared.outcome == crate::agent_lifecycle::providers::PreparationOutcome::Ready {
            error.context(crate::agent_lifecycle::DependencyPrepared)
        } else {
            error
        }
    };
    let mut spawn_result = match spawn_agent_process_for_source_with_provider(
        prepared.launch_command.as_deref().unwrap_or(agent_cmd),
        None,
        agent_id,
        source,
        ChildEnvironmentPolicy::ApplySharedProvider,
        provider_binding.spawn_selection(),
    ) {
        Ok(result) => result,
        Err(error) => {
            cold_start.complete(Some(ColdStartFailureKind::SpawnFailed));
            return Err(startup_error(
                error,
                crate::agent_lifecycle::StartupPhase::Spawn,
            ));
        }
    };
    tracing::info!(
        target: "master",
        program = %spawn_result.resolved_program,
        agent_cmd = %agent_cmd,
        agent_source = %source,
        "agent CLI spawned"
    );

    let stdin = match spawn_result.child.stdin.take() {
        Some(stdin) => stdin,
        None => {
            cold_start.complete(Some(ColdStartFailureKind::TransportFailed));
            return Err(anyhow!("agent CLI child has no stdin"));
        }
    };
    let process_stop = spawn_result.child.stop_token();
    // Routine stderr stays at debug because it may contain prompt / file
    // content. Pre-initialize stderr is buffered and promoted to warning only
    // if startup fails, so release logs retain package-manager diagnostics.
    let stderr_log = AgentStderrLog::new(key.to_string());
    let stderr_task = spawn_result
        .child
        .stderr
        .take()
        .map(|stderr| stderr_log.drain(stderr));
    let stdout = cold_start.take_stdout(&mut spawn_result.child).await?;

    let client = MasterClient {
        state: Arc::clone(state),
        agent_instance_id: Some(instance_id),
    };
    let builder = acp::Client
        .builder()
        .name("wta-master")
        .on_receive_request(
            {
                let client = client.clone();
                move |req: acp::schema::v1::AgentRequest, responder, _cx| {
                    let client = client.clone();
                    async move {
                        use acp::schema::v1::{AgentRequest as Q, ClientResponse as R};
                        match req {
                            Q::RequestPermissionRequest(args) => conn::respond_enum(
                                responder,
                                client
                                    .request_permission(args)
                                    .await
                                    .map(R::RequestPermissionResponse),
                            ),
                            Q::WriteTextFileRequest(args) => conn::respond_enum(
                                responder,
                                client
                                    .write_text_file(args)
                                    .await
                                    .map(R::WriteTextFileResponse),
                            ),
                            Q::ReadTextFileRequest(args) => conn::respond_enum(
                                responder,
                                client
                                    .read_text_file(args)
                                    .await
                                    .map(R::ReadTextFileResponse),
                            ),
                            Q::CreateTerminalRequest(args) => conn::respond_enum(
                                responder,
                                client
                                    .create_terminal(args)
                                    .await
                                    .map(R::CreateTerminalResponse),
                            ),
                            Q::TerminalOutputRequest(args) => conn::respond_enum(
                                responder,
                                client
                                    .terminal_output(args)
                                    .await
                                    .map(R::TerminalOutputResponse),
                            ),
                            Q::ReleaseTerminalRequest(args) => conn::respond_enum(
                                responder,
                                client
                                    .release_terminal(args)
                                    .await
                                    .map(R::ReleaseTerminalResponse),
                            ),
                            Q::WaitForTerminalExitRequest(args) => conn::respond_enum(
                                responder,
                                client
                                    .wait_for_terminal_exit(args)
                                    .await
                                    .map(R::WaitForTerminalExitResponse),
                            ),
                            Q::KillTerminalRequest(args) => conn::respond_enum(
                                responder,
                                client
                                    .kill_terminal(args)
                                    .await
                                    .map(R::KillTerminalResponse),
                            ),
                            _ => responder.respond_with_error(acp::Error::method_not_found()),
                        }
                    }
                }
            },
            acp::on_receive_request!(),
        )
        .on_receive_notification(
            {
                let client = client.clone();
                move |notif: acp::schema::v1::AgentNotification, _cx| {
                    let client = client.clone();
                    async move {
                        if let acp::schema::v1::AgentNotification::SessionNotification(notif) =
                            notif
                        {
                            let _ = client.session_notification(notif).await;
                        }
                        Ok(())
                    }
                }
            },
            acp::on_receive_notification!(),
        );
    let (conn, handle_io) = conn::spawn_client(
        builder,
        conn::byte_streams(stdin.compat_write(), stdout.compat()),
    );

    // Drive I/O before initialize, but leave retirement to confirmed process
    // cleanup. Removing the slot here could race its still-live descendants.
    {
        let key = key.clone();
        tokio::task::spawn_local(async move {
            match handle_io.await {
                Ok(()) => tracing::info!(
                    target: "master",
                    agent = %key,
                    "agent CLI ACP I/O loop ended cleanly — stopping its process"
                ),
                Err(e) => tracing::error!(
                    target: "master",
                    agent = %key,
                    error = %e,
                    "agent CLI ACP I/O loop ended with error — stopping its process"
                ),
            }
            process_stop.cancel();
        });
    }

    // Keep the child locally-owned ACROSS `initialize`. The child reaper
    // (which moves `child`) is installed only AFTER init succeeds. If init
    // fails/times out we kill the child here and return `Err` without a
    // detached task left holding a live subprocess — previously the reaper
    // was spawned first, so a failed init leaked the agent process, its
    // I/O task, and (via the empty `OnceCell`) triggered repeated respawns.
    let mut child = spawn_result.child;

    // Initialize this CLI. Native and npx cold starts can be slow, so keep
    // the same generous timeout the single-agent master used.
    let init_timeout_secs = AGENT_INITIALIZE_TIMEOUT_SECS;
    let init_outcome = initialize_agent(&conn).await;

    let mut init_resp = match init_outcome {
        Ok(Ok(resp)) => {
            stderr_log.mark_initialized();
            resp
        }
        Ok(Err(e)) => {
            // Kill the child so its stdio closes → the I/O task above ends
            // → `reap_agent` clears the pool slot. `kill_on_drop` is a
            // backstop when `child` drops at return.
            let stderr = cold_start
                .failed(
                    ColdStartFailureKind::InitializeFailed,
                    stderr_log.finish_failed_startup(&mut child, stderr_task),
                )
                .await?;
            let error = anyhow::Error::new(e).context(format!(
                "ACP initialize failed for {}{}",
                describe_agent_target(agent_cmd, source),
                format_startup_stderr(&stderr)
            ));
            let error = crate::agent_lifecycle::StartupDetails::attach(error, &stderr);
            return Err(startup_error(
                error,
                crate::agent_lifecycle::StartupPhase::Initialize,
            ));
        }
        Err(_) => {
            let stderr = cold_start
                .failed(
                    ColdStartFailureKind::Timeout,
                    stderr_log.finish_failed_startup(&mut child, stderr_task),
                )
                .await?;
            let error = anyhow!(
                "ACP initialize timed out after {init_timeout_secs}s — agent CLI {} did not respond{}",
                describe_agent_target(agent_cmd, source),
                format_startup_stderr(&stderr)
            ).context(crate::agent_lifecycle::StartupReason::TimedOut);
            return Err(startup_error(
                crate::agent_lifecycle::StartupDetails::attach(error, &stderr),
                crate::agent_lifecycle::StartupPhase::Initialize,
            ));
        }
    };
    cold_start.complete(None);

    // Init succeeded — install the child reaper now (takes ownership of
    // `child`). A later CLI exit drops just this agent from the pool so
    // the next helper respawns it; the master stays up for other agents.
    {
        let state = Arc::clone(state);
        let cell = Arc::clone(cell);
        let key = key.clone();
        let admission_key = command_intent.scope_key(
            agent_admission_key_with_provider(agent_cmd, agent_id, source, provider_binding),
            agent_id,
        );
        tokio::task::spawn_local(async move {
            let status = wait_for_agent_exit(&state, &key, &admission_key, &mut child).await;
            tracing::error!(
                target: "master",
                agent = %key,
                ?status,
                "agent CLI exited — removing from pool (master stays up for other agents)"
            );
            reap_agent(&state, &key, &cell, instance_id).await;
        });
    }

    // Prefer the host-supplied agent id (authoritative); fall back to
    // parsing the command line. Stamps each session's `cli_source`.
    let cli_source = crate::agent_sessions::CliSource::from_agent_id(&resolved_agent_id);
    tracing::info!(
        target: "master",
        agent_cmd = %agent_cmd,
        resolved_agent_id = %resolved_agent_id,
        cli_source = ?cli_source,
        "agent CLI initialize OK; cli_source resolved"
    );

    // Cache the actual launch binding, replacing any agent-supplied WTA metadata.
    // Every helper sharing this process receives the same category even if its
    // model catalog or global settings change later.
    crate::session_registry::inject_wta_meta(
        &mut init_resp.meta,
        &crate::session_registry::WtaMeta {
            resolved_model_source: Some(telemetry_model_source.to_string()),
            ..Default::default()
        },
    );
    let (cloud_catalog, start_clean_probe) = prepare_native_cloud_catalog(
        &resolved_agent_id,
        source,
        provider_binding,
        supplied_cloud_models,
    );
    let history_gate = state
        .history_queries
        .lock()
        .await
        .entry(key.clone())
        .or_default()
        .clone();
    let agent = Arc::new(AgentCli {
        instance_id,
        resolved_agent_id: resolved_agent_id.clone(),
        conn,
        cached_init_resp: init_resp,
        cli_source,
        source: source.clone(),
        cmd_key: key.clone(),
        cloud_catalog: Mutex::new(cloud_catalog),
        bound_helpers: Mutex::new(HashSet::new()),
        history_refresh: AgentHistoryRefresh {
            gate: history_gate,
            ..Default::default()
        },
        listed_ever: Mutex::new(HashSet::new()),
    });
    agent
        .history_refresh
        .target
        .set(history::HistoryTarget {
            command: agent_cmd.to_string(),
            agent_id: resolved_agent_id.clone(),
            source: source.clone(),
            provider: provider_binding.clone(),
            command_intent,
        })
        .map_err(|_| anyhow!("history target already configured"))?;
    state.agent_authentication.lock().await.insert(
        instance_id,
        Arc::new(AgentAuthenticationBridge {
            gate: Mutex::new(()),
            stderr: stderr_log,
        }),
    );
    state
        .agent_unbound_since
        .lock()
        .await
        .insert(instance_id, tokio::time::Instant::now());
    if !key.starts_with("model:") {
        if agent
            .cached_init_resp
            .agent_capabilities
            .session_capabilities
            .list
            .is_some()
        {
            let _ = ensure_history_source_with_binding(
                state,
                &key,
                &resolved_agent_id,
                agent_cmd,
                source,
                provider_binding.clone(),
                command_intent,
            )
            .await;
        }
        sync_history_source_on_chat_agent_spawn(state, &key, &agent).await;
    }

    if start_clean_probe {
        let command = agent_cmd.to_string();
        start_clean_cloud_catalog_probe(
            Arc::clone(state),
            Arc::clone(&agent),
            resolved_agent_id,
            async move { crate::protocol::acp::probe::probe_models(&command).await },
        );
    }

    Ok(agent)
}

/// Remove a dead agent CLI from the pool. Helpers still holding an
/// `Arc<AgentCli>` for it will error on their next request (and the
/// pane gets rebuilt); a fresh helper requesting the same `agent_cmd`
/// re-runs `spawn_one_agent`. Sessions owned by the dead agent are left
/// for the owning helper's disconnect cleanup (`drop_sessions_for_helper`).
async fn reap_agent(
    state: &Arc<MasterStateInner>,
    key: &AgentCmdKey,
    cell: &AgentCell,
    instance_id: AgentInstanceId,
) {
    // Record retirement before any await, even when initialize has not yet
    // published into the cell. Admission rechecks this marker under the pool
    // lock; an empty-cell reaper therefore cannot lose its generation.
    if cell
        .get()
        .is_none_or(|agent| agent.instance_id == instance_id)
    {
        retire_agent_cell(state, cell);
    }
    state.agent_authentication.lock().await.remove(&instance_id);
    state.agent_unbound_since.lock().await.remove(&instance_id);
    if let Some(agent) = cell.get().filter(|agent| agent.instance_id == instance_id) {
        if mark_history_refresh_retired(&agent.history_refresh).await {
            let agent = Arc::clone(agent);
            tokio::spawn(async move {
                retire_history_refresh_after_mark(&agent.history_refresh, agent.instance_id).await;
            });
        }
    }
    #[cfg(test)]
    let cleanup_pause = state.reap_agent_orphan_cleanup_pause.lock().await.clone();
    let removed = {
        let mut agents = state.agents.lock().await;
        let owns_generation = agents
            .get(key)
            .is_some_and(|current| Arc::ptr_eq(current, cell));
        let owns_instance = cell
            .get()
            .is_none_or(|agent| agent.instance_id == instance_id);
        if owns_generation && owns_instance {
            agents.remove(key);
            #[cfg(test)]
            if let Some(pause) = cleanup_pause {
                pause.agent_removed.notify_one();
                pause.resume_cleanup.notified().await;
            }
            // Keep the key unavailable until all generation-owned state is
            // gone. Pool publication takes `agents` first, so the consistent
            // order is agents -> orphaned_tabs -> orphaned_sessions.
            state
                .orphaned_tabs
                .lock()
                .await
                .retain(|_, (orphan_key, _, _)| orphan_key != key);
            state.orphaned_sessions.lock().await.remove(key);
            true
        } else {
            false
        }
    };
    let capabilities_removed = state
        .session_mcp_capabilities
        .remove_owner(instance_id)
        .await;
    tracing::info!(
        target: "master",
        agent = %key,
        pool_entry_removed = removed,
        capabilities_removed,
        "dead agent reaped; replacement pool entry preserved when present"
    );
}

async fn mark_history_refresh_retired(history_refresh: &AgentHistoryRefresh) -> bool {
    // Retirement and registry publication share a boundary, without holding
    // the pool lock or waiting for an ACP network request.
    let mutation = history_refresh.mutation_gate.lock().await;
    let first_retirement = !history_refresh
        .retired
        .swap(true, std::sync::atomic::Ordering::AcqRel);
    history_refresh.cancelled.cancel();
    drop(mutation);
    first_retirement
}

async fn retire_history_refresh_after_mark(
    history_refresh: &AgentHistoryRefresh,
    owner_id: AgentInstanceId,
) {
    let mut refresh = history_refresh.gate.lock().await;
    if refresh.owner == Some(owner_id) {
        if let Err(error) = refresh.query.stop().await {
            tracing::error!(target: "master_history", %error, "retired history process cleanup failed; replacement remains gated");
        }
    }
}

#[cfg(test)]
async fn retire_history_refresh(history_refresh: &AgentHistoryRefresh, owner_id: AgentInstanceId) {
    if mark_history_refresh_retired(history_refresh).await {
        retire_history_refresh_after_mark(history_refresh, owner_id).await;
    }
}

#[cfg(test)]
async fn retire_agent_history(agent: &AgentCli) {
    retire_history_refresh(&agent.history_refresh, agent.instance_id).await;
}

/// Per-helper-connection task. Wraps the named pipe in an
/// `AgentSideConnection`, runs both its I/O loop and a notification
/// forwarder until the helper disconnects.
async fn serve_helper(
    helper_id: HelperId,
    pipe: NamedPipeServer,
    state: Arc<MasterStateInner>,
) -> Result<()> {
    tracing::info!(target: "master", helper_id = ?helper_id, "helper connected");
    register_connected_helper(&state, helper_id).await;

    let (notif_tx, mut notif_rx) =
        mpsc::channel::<acp::schema::v1::SessionNotification>(NOTIF_CHANNEL_CAPACITY);
    let mut usage_generation_rx = state.usage_generation.subscribe();

    // Second channel: master-originated ExtNotifications fanned out by
    // `broadcast_ext_to_helpers`. Kept separate from `notif_tx` so the
    // per-session and live-set fan-out paths don't collide on the
    // wire-write loop below; the `tokio::select!` can dispatch each to
    // the appropriate `AgentSideConnection` method without an enum
    // discriminator at every write site.
    let (ext_tx, mut ext_rx) = mpsc::unbounded_channel::<acp::schema::v1::ExtNotification>();
    {
        let mut subs = state.helper_ext_subscribers.lock().await;
        subs.insert(helper_id, ext_tx);
    }

    // Shared with `HelperHandler` so it can stash the helper's
    // outbound `AgentSideConnection` into `HelperRoute.forwarder` at
    // `new_session` / `load_session` time. `OnceLock` because the
    // conn doesn't exist until `AgentSideConnection::new` returns,
    // but we populate it strictly before `handle_io` is polled below.
    //
    // Stored as `Weak` (not `Arc`) to avoid a reference cycle: the
    // conn owns the handler, the handler owns this slot — if the
    // slot held a strong `Arc` back to the conn, the conn could
    // never drop after helper disconnect.
    let agent_side_slot: Arc<OnceLock<conn::AgentLink>> = Arc::new(OnceLock::new());

    let handler = HelperHandler {
        helper_id,
        // Resolved lazily during this helper's `initialize` (see
        // HelperHandler::initialize → get_or_spawn_agent).
        agent: Arc::new(OnceCell::new()),
        state: Arc::clone(&state),
        replacement_gate: Arc::new(Mutex::new(())),
        notif_tx,
        agent_side_slot: Arc::clone(&agent_side_slot),
    };

    let (read_half, write_half) = tokio::io::split(pipe);
    let outgoing = write_half.compat_write();
    let incoming = read_half.compat();

    let builder = acp::Agent
        .builder()
        .name("wta-master-helper")
        .on_receive_request(
            {
                let h = handler.clone();
                move |req: conn::SetSessionModelRequest,
                      responder: acp::Responder<conn::SetSessionModelResponse>,
                      _cx| {
                    let h = h.clone();
                    async move {
                        match h.set_session_model(req).await {
                            Ok(response) => responder.respond(response),
                            Err(error) => responder.respond_with_error(error),
                        }
                    }
                }
            },
            acp::on_receive_request!(),
        )
        .on_receive_request(
            {
                let h = handler.clone();
                move |req: acp::schema::v1::ClientRequest, responder, _cx| {
                    let h = h.clone();
                    async move {
                        use acp::schema::v1::{AgentResponse as R, ClientRequest as Q};
                        match req {
                            Q::InitializeRequest(a) => conn::respond_enum(
                                responder,
                                h.initialize(a).await.map(R::InitializeResponse),
                            ),
                            Q::AuthenticateRequest(a) => conn::respond_enum(
                                responder,
                                h.authenticate(a).await.map(R::AuthenticateResponse),
                            ),
                            Q::NewSessionRequest(a) => conn::respond_enum(
                                responder,
                                h.new_session(a).await.map(R::NewSessionResponse),
                            ),
                            Q::LoadSessionRequest(a) => conn::respond_enum(
                                responder,
                                h.load_session(a).await.map(R::LoadSessionResponse),
                            ),
                            Q::CloseSessionRequest(a) => conn::respond_enum(
                                responder,
                                h.close_session(a).await.map(R::CloseSessionResponse),
                            ),
                            Q::SetSessionModeRequest(a) => conn::respond_enum(
                                responder,
                                h.set_session_mode(a).await.map(R::SetSessionModeResponse),
                            ),
                            Q::SetSessionConfigOptionRequest(a) => conn::respond_enum(
                                responder,
                                h.set_session_config_option(a)
                                    .await
                                    .map(R::SetSessionConfigOptionResponse),
                            ),
                            Q::ListSessionsRequest(a) => conn::respond_enum(
                                responder,
                                h.list_sessions(a).await.map(R::ListSessionsResponse),
                            ),
                            Q::PromptRequest(a) => h.prompt(a, responder).await,
                            Q::ExtMethodRequest(a) => conn::respond_enum(
                                responder,
                                h.ext_method(a).await.map(R::ExtMethodResponse),
                            ),
                            _ => responder.respond_with_error(acp::Error::method_not_found()),
                        }
                    }
                }
            },
            acp::on_receive_request!(),
        )
        .on_receive_notification(
            {
                let h = handler.clone();
                move |notif: acp::schema::v1::ClientNotification, _cx| {
                    let h = h.clone();
                    async move {
                        if let acp::schema::v1::ClientNotification::CancelNotification(n) = notif {
                            let _ = h.cancel(n).await;
                        }
                        Ok(())
                    }
                }
            },
            acp::on_receive_notification!(),
        );

    let (agent_side_conn, handle_io) =
        conn::spawn_agent(builder, conn::byte_streams(outgoing, incoming));
    // Populate BEFORE the I/O loop drives any inbound request so handlers see a
    // ready forwarder. The link is cheap-Clone (`ConnectionTo` handle), so no
    // Arc/Weak cycle worry like the old object connection.
    let _ = agent_side_slot.set(agent_side_conn.clone());

    tokio::pin!(handle_io);
    let result = loop {
        tokio::select! {
            io_result = &mut handle_io => {
                break io_result.map_err(|e| anyhow!(e));
            }
            Some(notif) = notif_rx.recv() => {
                let sid = notif.session_id.clone();
                let kind = notification_kind(&notif);
                // Per-streamed-chunk; trace-only to keep default debug logs
                // readable (this line alone dominated the master log volume).
                tracing::trace!(
                    target: "master",
                    step = "master→helper",
                    op = "session_notification",
                    helper_id = ?helper_id,
                    session_id = ?sid,
                    kind = %kind,
                    "writing agent CLI notification to helper pipe"
                );
                if let Err(err) = agent_side_conn.session_notification(notif).await {
                    tracing::warn!(
                        target: "master",
                        helper_id = ?helper_id,
                        session_id = ?sid,
                        kind = %kind,
                        error = %err,
                        "forwarding session_notification to helper failed"
                    );
                }
            }
            changed = usage_generation_rx.changed() => {
                if changed.is_err() {
                    continue;
                }
                let pending = {
                    let mut pending = state.pending_usage.lock().await;
                    pending
                        .take_for_helper(helper_id)
                        .into_iter()
                        .map(|(_, notification)| notification)
                        .collect::<Vec<_>>()
                };
                for notification in pending {
                    let session_id = notification.session_id.clone();
                    if let Err(error) = agent_side_conn.session_notification(notification).await {
                        tracing::warn!(
                            target: "master",
                            helper_id = ?helper_id,
                            session_id = ?session_id,
                            error = %error,
                            "forwarding coalesced usage update to helper failed"
                        );
                    }
                }
            }
            Some(ext) = ext_rx.recv() => {
                let method = ext.method.clone();
                tracing::debug!(
                    target: "master",
                    step = "master→helper",
                    op = "ext_notification",
                    helper_id = ?helper_id,
                    method = %method,
                    "writing live-set ext-notification to helper pipe"
                );
                if let Err(err) = agent_side_conn.ext_notification(ext).await {
                    tracing::warn!(
                        target: "master",
                        helper_id = ?helper_id,
                        method = %method,
                        error = %err,
                        "forwarding ext_notification to helper failed"
                    );
                }
            }
            else => {
                break Ok(());
            }
        }
    };

    // Close the private subscriber before any potentially slow session cleanup.
    // This retires auth progress even while the provider's RPC remains pending.
    drop(ext_rx);
    // Unregister BEFORE dropping sessions: prevents a race where
    // `drop_sessions_for_helper` would broadcast `session_removed`
    // to ourselves (harmless but pointless, and our `ext_rx` is
    // already gone). After this point peers fan-out skips us.
    {
        let mut subs = state.helper_ext_subscribers.lock().await;
        subs.remove(&helper_id);
    }
    state.helper_roles.lock().await.remove(&helper_id);
    if let Some(agent) = handler.agent.get() {
        let now_unbound = {
            let mut helpers = agent.bound_helpers.lock().await;
            helpers.remove(&helper_id);
            helpers.is_empty()
        };
        if now_unbound && !agent.cmd_key.starts_with("model:") {
            state
                .agent_unbound_since
                .lock()
                .await
                .insert(agent.instance_id, tokio::time::Instant::now());
        }
    }

    let cleanup = cleanup_disconnected_helper(&handler).await;
    if let Some(agent) = handler.agent.get() {
        retire_unbound_model_agent(&state, agent).await;
    }

    tracing::info!(
        target: "master",
        helper_id = ?helper_id,
        sessions_owned = cleanup.sessions_owned,
        sessions_fallback_retired = cleanup.sessions_fallback_retired,
        intentional_close = cleanup.intentional_close,
        "helper ownership retired; automatic recovery disabled"
    );

    result
}

async fn retire_unbound_model_agent(state: &MasterStateInner, agent: &Arc<AgentCli>) {
    if !agent.cmd_key.starts_with("model:") {
        return;
    }

    let removed = {
        let mut agents = state.agents.lock().await;
        let matches_instance = agents
            .get(&agent.cmd_key)
            .and_then(|cell| cell.get())
            .is_some_and(|current| Arc::ptr_eq(current, agent));
        if !matches_instance || !agent.bound_helpers.lock().await.is_empty() {
            false
        } else {
            agents.remove(&agent.cmd_key).is_some()
        }
    };
    if removed {
        tracing::info!(
            target: "master",
            agent = %agent.cmd_key,
            "retiring unbound model-specific agent CLI"
        );
        agent.conn.shutdown();
    }
}

async fn bind_helper_to_agent(
    state: &MasterStateInner,
    agent: &Arc<AgentCli>,
    helper_id: HelperId,
) -> bool {
    let bound = {
        let agents = state.agents.lock().await;
        let matches_instance = agents
            .get(&agent.cmd_key)
            .and_then(|cell| cell.get())
            .is_some_and(|current| Arc::ptr_eq(current, agent));
        if !matches_instance {
            false
        } else {
            agent.bound_helpers.lock().await.insert(helper_id);
            true
        }
    };
    if bound {
        state
            .agent_unbound_since
            .lock()
            .await
            .remove(&agent.instance_id);
    }
    bound
}

async fn acquire_and_bind_agent<F, Fut>(
    state: &MasterStateInner,
    helper_id: HelperId,
    mut acquire: F,
) -> Result<Arc<AgentCli>>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<Arc<AgentCli>>>,
{
    loop {
        let agent = acquire().await?;
        if bind_helper_to_agent(state, &agent, helper_id).await {
            return Ok(agent);
        }
    }
}

struct DisconnectedHelperCleanup {
    sessions_owned: usize,
    sessions_fallback_retired: usize,
    intentional_close: bool,
}

async fn cleanup_disconnected_helper(handler: &HelperHandler) -> DisconnectedHelperCleanup {
    let state = &handler.state;
    let helper_id = handler.helper_id;

    // Fence the helper before waiting for an in-flight replacement. The
    // destructive tombstone keeps finish_failed_pending_session from clearing
    // the closing marker when that transaction fails. FIFO-queued replacements
    // therefore reject at owner publication before reaching the provider, and
    // holding the gate through cleanup prevents later state installation.
    let disconnect_added_closing_marker = {
        let _ownership_guard = state.tab_ownership_gate.lock().await;
        let added = state.closing_session_helpers.lock().await.insert(helper_id);
        state
            .destructive_session_helpers
            .lock()
            .await
            .insert(helper_id);
        added
    };
    let _replacement_guard = handler.replacement_gate.lock().await;

    // A disconnected helper is terminal: do not preserve or automatically
    // resume its live ACP sessions. Cancel and close each session while the
    // route still proves ownership, then retire any route whose provider-side
    // cleanup failed or is unsupported. Historical provider data remains
    // available for an explicit user-initiated session/load later.
    let owned_sessions = {
        let routes = state.session_to_helper.lock().await;
        routes
            .iter()
            .filter_map(|(session_id, route)| {
                (route.helper_id == helper_id).then(|| session_id.clone())
            })
            .collect::<Vec<_>>()
    };
    if let Some(agent) = handler.agent.get() {
        for session_id in &owned_sessions {
            if let Err(error) = close_and_retire_replaced_session(
                &state,
                helper_id,
                agent,
                session_id,
                SESSION_CLOSE_TIMEOUT,
            )
            .await
            {
                tracing::error!(
                    target: "master",
                    helper_id = ?helper_id,
                    session_id = %session_id,
                    error = %error,
                    "failed to close ACP session after helper disconnect; retiring local route"
                );
            }
        }
    }
    let fallback_retired = drop_sessions_for_helper(state, helper_id).await;

    let pending_mcp = state.pending_session_mcp.lock().await.remove(&helper_id);
    if let Some(pending_mcp) = pending_mcp {
        state.session_mcp_capabilities.cancel(&pending_mcp).await;
    }

    let (closing_marker_present, _) =
        consume_disconnected_helper_retirement_state(&state, helper_id).await;
    DisconnectedHelperCleanup {
        sessions_owned: owned_sessions.len(),
        sessions_fallback_retired: fallback_retired.len(),
        intentional_close: closing_marker_present && !disconnect_added_closing_marker,
    }
}

async fn consume_disconnected_helper_retirement_state(
    state: &MasterStateInner,
    helper_id: HelperId,
) -> (bool, Option<HelperRecoveryMeta>) {
    let _ownership_guard = state.tab_ownership_gate.lock().await;
    let pending_removed = state
        .pending_session_helpers
        .lock()
        .await
        .remove(&helper_id)
        .is_some();
    let intentional_close = state
        .closing_session_helpers
        .lock()
        .await
        .remove(&helper_id);
    state
        .destructive_session_helpers
        .lock()
        .await
        .remove(&helper_id);
    state
        .active_retirement_helpers
        .lock()
        .await
        .remove(&helper_id);
    state
        .closing_session_results
        .lock()
        .await
        .remove(&helper_id);
    state.connected_helpers.lock().await.remove(&helper_id);
    state
        .unresolved_owner_retirements
        .lock()
        .await
        .remove(&helper_id);
    state.tab_retirement_fences.lock().await.retain(|_, fence| {
        fence.outgoing_helpers.remove(&helper_id);
        fence.phase == TabRetirementPhase::Fencing || !fence.outgoing_helpers.is_empty()
    });
    let recovery = state.helper_meta.lock().await.remove(&helper_id);
    if pending_removed {
        state.session_transaction_changed.notify_waiters();
    }

    (intentional_close, recovery)
}

/// Remove every `session_to_helper` entry owned by `helper_id` and return
/// the dropped `SessionId`s (used for disconnect diagnostics). Factored out
/// of `serve_helper` so the cleanup is
/// unit-testable without a real named pipe.
async fn drop_sessions_for_helper(
    state: &MasterStateInner,
    helper_id: HelperId,
) -> Vec<acp::schema::v1::SessionId> {
    let candidates = {
        let map = state.session_to_helper.lock().await;
        map.iter_qualified()
            .filter_map(|(key, route)| {
                (route.helper_id == helper_id)
                    .then(|| (key.session_id.clone(), key.agent_instance_id))
            })
            .collect::<Vec<_>>()
    };
    let mut victims = Vec::with_capacity(candidates.len());
    for (session_id, agent_instance_id) in candidates {
        let gate = session_lifecycle_gate_for_instance(state, &session_id, agent_instance_id).await;
        let _guard = gate.lock().await;
        let removed = {
            let mut map = state.session_to_helper.lock().await;
            if map
                .get_for_instance(&session_id, agent_instance_id)
                .is_some_and(|route| route.helper_id == helper_id)
            {
                map.remove_for_instance(&session_id, agent_instance_id);
                true
            } else {
                false
            }
        };
        if !removed {
            continue;
        }
        let agent = {
            let agents = state.agents.lock().await;
            agents
                .values()
                .filter_map(|cell| cell.get())
                .find(|agent| agent.instance_id == agent_instance_id)
                .cloned()
        };
        let route_key = LiveRouteKey::new(agent_instance_id, session_id.clone());
        let identity = agent
            .as_deref()
            .map(|agent| session_identity_for_agent(agent, &session_id));
        retire_exact_session_state_gate_held(state, &route_key, identity.as_ref()).await;
        victims.push(session_id);
    }
    victims
}

/// Fan an ACP `ExtNotification` out to every currently-attached helper.
///
/// Sends are non-blocking (`UnboundedSender::send` is a sync call that
/// returns immediately); any `SendError` here means the helper's
/// `serve_helper` loop has dropped its receiver, so we prune that
/// helper from the subscriber map. The loop is `O(N_helpers)` under a
/// single lock; we expect N to be tiny (one per WT window/agent pane)
/// so a lock-while-iterate is fine.
pub(crate) async fn broadcast_ext_to_helpers(
    state: &MasterStateInner,
    notification: acp::schema::v1::ExtNotification,
) {
    broadcast_ext_to_helpers_impl(state, notification, true).await;
}

async fn broadcast_ext_to_helpers_impl(
    state: &MasterStateInner,
    notification: acp::schema::v1::ExtNotification,
    notify_terminal: bool,
) {
    let notify_terminal = notify_terminal
        && &*notification.method == crate::session_registry::INTELLTERM_METHOD_SESSIONS_CHANGED;
    let mut subs = state.helper_ext_subscribers.lock().await;
    let mut dead: Vec<HelperId> = Vec::new();
    for (helper_id, tx) in subs.iter() {
        if let Err(err) = tx.send(notification.clone()) {
            tracing::warn!(
                target: "master",
                helper_id = ?helper_id,
                method = %notification.method,
                error = %err,
                "helper ext-notification channel closed; pruning subscriber"
            );
            dead.push(*helper_id);
        }
    }
    for helper_id in dead {
        subs.remove(&helper_id);
    }
    drop(subs);
    if notify_terminal {
        crate::wt_protocol_events::send(crate::wt_protocol_events::session_registry_changed_event());
    }
}

/// Only activity events leave registry membership and pane ownership unchanged.
/// Binding changes need a snapshot: a delta cannot remove Terminal's old pane entry.
fn session_event_is_activity_only(event: &crate::agent_sessions::SessionEvent) -> bool {
    use crate::agent_sessions::SessionEvent;
    matches!(
        event,
        SessionEvent::QualifiedHook { .. }
            | SessionEvent::ToolStarting { .. }
            | SessionEvent::ToolCompleted { .. }
            | SessionEvent::ToolReturned { .. }
            | SessionEvent::Notification { .. }
            | SessionEvent::InteractionNotification { .. }
            | SessionEvent::WorkingDirectoryChanged { .. }
    )
}

/// Helpers still refetch. A known, bound activity row can use a complete status
/// delta; structural changes and unbound rows require generic invalidation.
async fn broadcast_session_status_change(state: &MasterStateInner, session_id: Option<&str>) {
    let delta_published = if let Some(session_id) = session_id {
        publish_session_status_delta(state, session_id).await
    } else {
        false
    };
    broadcast_ext_to_helpers_impl(
        state,
        crate::session_registry::build_sessions_changed_notification(),
        !delta_published,
    )
    .await;
}

async fn publish_session_status_delta(state: &MasterStateInner, session_id: &str) -> bool {
    let sid = acp::schema::v1::SessionId::new(session_id.to_string());
    let Some(row) = state.registry.lookup_effective(&sid).await else {
        return false;
    };
    let Some(status) = row.status.as_ref() else {
        return false;
    };
    if row.pane_session_id.as_deref().is_none_or(str::is_empty) {
        return false;
    }
    crate::wt_protocol_events::send(crate::wt_protocol_events::session_status_changed_event(
        session_id,
        row.pane_session_id.as_deref(),
        row.provider_id.as_deref(),
        row.last_activity_at_ms,
        status,
        row.cwd.to_str().filter(|cwd| !cwd.is_empty()),
        row.origin.as_ref(),
    ));
    true
}

/// Called only under the per-connection refresh gate. Failure is not an empty list.
async fn host_session_list_raw(
    subject: &HistorySubject<'_>,
    refresh: &mut HistoryRefreshState,
    complete_inventory: bool,
) -> Result<acp::schema::v1::ListSessionsResponse, HistoryRefreshFailure> {
    use std::sync::atomic::Ordering;
    if !subject.supports_list_capability
        || !subject
            .history_refresh
            .supports_list
            .load(Ordering::Acquire)
    {
        return Err(HistoryRefreshFailure::Other);
    }

    if refresh.owner.is_some_and(|owner| owner != subject.owner_id) {
        if let Err(error) = refresh.query.stop().await {
            tracing::error!(target: "master_history", %error, "previous history generation remains quarantined");
            return Err(HistoryRefreshFailure::Other);
        }
    }
    refresh.owner = Some(subject.owner_id);
    if !refresh.query.in_flight() {
        refresh.listing_started_at_ms = Some(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis() as u64,
        );
    }
    match refresh
        .query
        .poll(
            subject.history_refresh.target.get(),
            &subject.history_refresh.cancelled,
            complete_inventory,
        )
        .await
    {
        Ok(history::HistoryPollOutcome::Listed(response)) => Ok(response),
        Ok(history::HistoryPollOutcome::Unsupported) => {
            subject
                .history_refresh
                .supports_list
                .store(false, Ordering::Release);
            Err(HistoryRefreshFailure::Other)
        }
        Err(error) => Err(error),
    }
}

/// Legacy fallback for rows without a qualified provider identity.
/// Newly listed custom history uses the actual custom provider ID instead.
fn stamped_cli(cli: Option<&crate::agent_sessions::CliSource>) -> crate::agent_sessions::CliSource {
    cli.cloned()
        .unwrap_or_else(|| crate::agent_sessions::CliSource::Unknown("custom".into()))
}

/// Host history from `subject`'s `session/list`, gated on the
/// `sessionCapabilities.list` capability. `None` when unsupported (Gemini,
/// non-ACP custom) / failed — distinct from `Some(vec![])` (listed, but empty),
/// which the reconcile needs to authoritatively drop stale rows. No on-disk
/// fallback by design.
///
/// Rows are stamped with **`subject`'s** CLI and execution source, never the
/// master's launch CLI or a blanket `Host`: an agent enumerates only its own
/// sessions, and master multiplexes several across host and WSL at once.
async fn host_history_via_acp(
    state: &MasterStateInner,
    subject: &HistorySubject<'_>,
    sessions: &[acp::schema::v1::SessionInfo],
) -> Option<Vec<crate::agent_sessions::AgentSession>> {
    let cli = subject.cli_source.cloned().unwrap_or_else(|| {
        crate::agent_sessions::CliSource::Unknown(subject.resolved_agent_id.to_string())
    });
    // Class-A (agent-pane) exclusion. The on-disk index is written by the helper
    // *after* session/new lands, so a just-created pane session can be returned by
    // session/list before its index line exists, leaking a phantom historical row.
    // Master routes every session/new, so its live `session_to_helper` keys are the
    // authoritative live-pane set — union them in to close that race.
    let mut idx = match tokio::task::spawn_blocking(crate::agent_pane_origin::load_default_index)
        .await
    {
        Ok(index) => index,
        Err(error) => {
            tracing::warn!(target: "master_history", %error, "could not load agent-pane origin index");
            return None;
        }
    };
    let mut matching_instances = HashSet::from([subject.owner_id]);
    {
        let agents = state.agents.lock().await;
        for cell in agents.values() {
            if let Some(pooled) = cell.get() {
                if pooled
                    .resolved_agent_id
                    .eq_ignore_ascii_case(subject.resolved_agent_id)
                    && pooled.source == *subject.source
                {
                    matching_instances.insert(pooled.instance_id);
                }
            }
        }
    }
    let routes = state.session_to_helper.lock().await;
    extend_live_origin_index_for_instances(
        &mut idx,
        &routes,
        &matching_instances,
        subject.resolved_agent_id,
        subject.source.session_location(),
    );
    drop(routes);
    Some(crate::session_history::classify_and_map(
        sessions,
        &idx,
        // Where this agent's sessions actually live. Blanket-stamping `Host`
        // collapsed host Copilot, Copilot in WSL Debian, and Copilot in WSL
        // Ubuntu into one indistinguishable set — they share a `CliSource`,
        // so `location` is the only thing that separates them. The live
        // `session/new` path already stamps the bound agent's source; this is
        // the historical path catching up.
        subject.source.session_location(),
        &cli,
    ))
}

#[cfg(test)]
fn extend_live_origin_index_for_agent(
    idx: &mut crate::agent_pane_origin::OriginIndex,
    routes: &LiveRouteTable,
    agent_instance_id: AgentInstanceId,
    provider_id: &str,
    location: crate::agent_sessions::SessionLocation,
) {
    let instances = HashSet::from([agent_instance_id]);
    extend_live_origin_index_for_instances(idx, routes, &instances, provider_id, location);
}

fn extend_live_origin_index_for_instances(
    idx: &mut crate::agent_pane_origin::OriginIndex,
    routes: &LiveRouteTable,
    agent_instance_ids: &HashSet<AgentInstanceId>,
    provider_id: &str,
    location: crate::agent_sessions::SessionLocation,
) {
    for (route_key, _) in routes.iter_qualified() {
        if !agent_instance_ids.contains(&route_key.agent_instance_id) {
            continue;
        }
        if let Some(key) = crate::session_registry::HistoryRowKey::new(
            provider_id,
            location.clone(),
            route_key.session_id.to_string(),
            None,
        ) {
            idx.insert_qualified(
                key,
                crate::agent_pane_origin::OriginRecord {
                    pane_session_id: None,
                },
            );
        }
    }
}

/// Raw host `session/list` as session_id → title, UNFILTERED (includes Class-A
/// agent-pane rows, whose live registry entries still need synthetic-title
/// upgrades). Empty when `subject` can't list.
fn titles_from_listing(
    cli_source: Option<&crate::agent_sessions::CliSource>,
    sessions: &[acp::schema::v1::SessionInfo],
) -> std::collections::HashMap<String, String> {
    sessions
        .iter()
        .filter_map(|row| {
            row.title
                .clone()
                // Drop candidates that must never become a display name — most
                // notably the delegate's injected first-message echo, which an
                // agent CLI (e.g. Copilot) briefly reports as a session's
                // `session/list` title before it generates its real summary and
                // which embeds the `## Terminal Context (pane …)` block.
                // `refresh_titles_from_listing` applies the same predicate at
                // the point of mutation.
                .filter(|title| crate::session_registry::title_is_displayable(cli_source, title))
                .map(|title| (row.session_id.to_string(), title))
        })
        .collect()
}

#[cfg(test)]
fn host_acp_cwd_enabled(agent: &AgentCli) -> bool {
    host_acp_cwd_enabled_for(
        &agent.resolved_agent_id,
        &agent.source,
        agent.cached_init_resp.agent_info.as_ref(),
    )
}

fn host_acp_cwd_candidate(
    resolved_agent_id: &str,
    source: &crate::agent_source::AgentSource,
) -> bool {
    source.session_location() == crate::agent_sessions::SessionLocation::Host
        && matches!(resolved_agent_id, "copilot" | "claude" | "opencode")
}

fn host_acp_cwd_enabled_for(
    resolved_agent_id: &str,
    source: &crate::agent_source::AgentSource,
    agent_info: Option<&acp::schema::v1::Implementation>,
) -> bool {
    if source.session_location() != crate::agent_sessions::SessionLocation::Host {
        return false;
    }
    match resolved_agent_id {
        "copilot" | "claude" => true,
        "opencode" => agent_info.is_some_and(|info| {
            if info.name != "OpenCode" {
                return false;
            }
            let version = info.version.strip_prefix('v').unwrap_or(&info.version);
            let Some((minor, patch)) = version.strip_prefix("2.").and_then(|v| v.split_once('.'))
            else {
                return false;
            };
            minor.parse::<u32>().is_ok() && patch.parse::<u32>().is_ok()
        }),
        _ => false,
    }
}

#[cfg(test)]
async fn sync_host_history(
    state: &MasterStateInner,
    agent: &AgentCli,
    refresh: &mut HistoryRefreshState,
) -> Result<(bool, usize), HistoryRefreshFailure> {
    sync_host_history_subject(state, &agent.history_subject(), refresh).await
}

/// Sync master's history rows for `subject` to its `session/list` (the
/// single source of truth for THAT CLI): add newly-listed sessions and drop
/// terminal Class-B rows it no longer lists (phantoms, CLI-side deletes).
/// No-op when the agent can't list (unsupported / failed / timed out) so a
/// transient error never wipes the view. Returns `(changed, listed_count)`, or
/// a typed failure when the agent couldn't be listed or its result applied.
async fn sync_host_history_subject(
    state: &MasterStateInner,
    subject: &HistorySubject<'_>,
    refresh: &mut HistoryRefreshState,
) -> Result<(bool, usize), HistoryRefreshFailure> {
    let permit = if uses_custom_acp_catalog_for(subject.resolved_agent_id, subject.source) {
        let permit = state.custom_agent_commands.lock().await.permit_for(
            subject.resolved_agent_id,
            subject.source,
            subject.cmd_key,
            subject.history_refresh,
            state,
        );
        let Some((epoch, cancelled)) = permit else {
            if let Err(error) = refresh.query.stop().await {
                tracing::warn!(target: "master_history", %error, "obsolete custom ACP history query could not stop");
            }
            return Err(HistoryRefreshFailure::Other);
        };
        if refresh.catalog_epoch != Some(epoch) {
            if refresh.catalog_epoch.is_some() {
                refresh
                    .query
                    .stop()
                    .await
                    .map_err(|_| HistoryRefreshFailure::Other)?;
                refresh.query = history::HistoryQuery::default();
                refresh.failures = 0;
                refresh.last_count = None;
            }
            refresh.cwd_baseline = None;
            refresh.catalog_epoch = Some(epoch);
        }
        Some((epoch, cancelled))
    } else {
        None
    };
    let track_cwd_baseline = host_acp_cwd_candidate(subject.resolved_agent_id, subject.source);
    if track_cwd_baseline
        && (!refresh.query.in_flight()
            || refresh.owner != Some(subject.owner_id)
            || refresh.cwd_baseline.is_none())
    {
        refresh.cwd_baseline = Some(
            state
                .registry
                .snapshot()
                .await
                .into_iter()
                .filter(|row| {
                    row_belongs_to_subject(row, subject.resolved_agent_id, subject.source)
                })
                .map(|row| {
                    (
                        crate::session_registry::SessionIdentity::from_info(&row),
                        row.cwd_revision(),
                    )
                })
                .collect(),
        );
    }
    let complete_inventory = state
        .registry
        .has_pending_native_inference(
            subject.resolved_agent_id,
            &subject.source.session_location(),
        )
        .await
        || (uses_custom_acp_catalog_for(subject.resolved_agent_id, subject.source)
            && state
                .custom_agent_commands
                .lock()
                .await
                .bindings
                .get(&subject.resolved_agent_id.to_ascii_lowercase())
                .is_some_and(|binding| binding.needs_complete_inventory));
    let poll = async {
        if let Some((_, cancelled)) = &permit {
            tokio::select! {
                biased;
                _ = cancelled.cancelled() => Err(HistoryRefreshFailure::Other),
                result = host_session_list_raw(subject, refresh, complete_inventory) => result,
            }
        } else {
            host_session_list_raw(subject, refresh, complete_inventory).await
        }
    }
    .await;
    if permit
        .as_ref()
        .is_some_and(|(_, cancelled)| cancelled.is_cancelled())
    {
        refresh
            .query
            .stop()
            .await
            .map_err(|_| HistoryRefreshFailure::Other)?;
        return Err(HistoryRefreshFailure::Other);
    }
    let listing = match poll {
        Ok(listing) => listing,
        Err(error) => {
            if !refresh.query.in_flight() {
                refresh.cwd_baseline = None;
            }
            return Err(error);
        }
    };
    let host_acp_cwd = host_acp_cwd_enabled_for(
        subject.resolved_agent_id,
        subject.source,
        refresh
            .query
            .last_agent_info()
            .or(subject.pooled_agent_info),
    );
    let listing_started_at_ms = refresh.listing_started_at_ms.unwrap_or(0);
    let prior_rows = refresh.cwd_baseline.take().unwrap_or_default();
    let listing_complete = listing.next_cursor.is_none();
    let sessions = listing.sessions;
    if subject
        .history_refresh
        .retired
        .load(std::sync::atomic::Ordering::Acquire)
    {
        return Err(HistoryRefreshFailure::Other);
    }
    let first_page_ids: HashSet<_> = sessions
        .iter()
        .map(|row| row.session_id.to_string())
        .collect();
    let classify = async {
        let rows = host_history_via_acp(state, subject, &sessions)
            .await
            .ok_or(HistoryRefreshFailure::Other)?;
        let mutation = subject.history_refresh.mutation_gate.lock().await;
        Ok::<_, HistoryRefreshFailure>((rows, mutation))
    };
    let (mut rows, _mutation) = if let Some((_, cancelled)) = &permit {
        tokio::select! {
            biased;
            _ = cancelled.cancelled() => {
                refresh.query.stop().await.map_err(|_| HistoryRefreshFailure::Other)?;
                return Err(HistoryRefreshFailure::Other);
            },
            result = classify => result?,
        }
    } else {
        classify.await?
    };
    // Identity inference must see untitled candidates too; otherwise filtering
    // history could turn an ambiguous inventory into a false unique match.
    let inference_inventory: Vec<_> = rows
        .iter()
        .map(crate::session_registry::agent_session_to_session_info)
        .collect();
    crate::session_history::retain_titled_history(&mut rows, &sessions);
    // Hold the catalog guard through every registry commit, not just a pre-check.
    let mut catalog = if let Some((epoch, _)) = &permit {
        let catalog = state.custom_agent_commands.lock().await;
        if catalog
            .permit_for(
                subject.resolved_agent_id,
                subject.source,
                subject.cmd_key,
                subject.history_refresh,
                state,
            )
            .is_none_or(|(current, _)| current != *epoch)
        {
            return Err(HistoryRefreshFailure::Other);
        }
        Some(catalog)
    } else {
        None
    };
    if subject
        .history_refresh
        .retired
        .load(std::sync::atomic::Ordering::Acquire)
    {
        return Err(HistoryRefreshFailure::Other);
    }
    let listed_ids: std::collections::HashSet<String> =
        rows.iter().map(|r| r.key.clone()).collect();
    // Must match how `host_history_via_acp` stamped those same rows, or an
    // unrecognized (custom) agent could never prove authority over its own
    // rows and reconcile would silently never prune.
    let listing_cli = subject.cli_source.cloned().unwrap_or_else(|| {
        crate::agent_sessions::CliSource::Unknown(subject.resolved_agent_id.to_string())
    });
    let listing_cli = Some(&listing_cli);
    // Ids THIS agent observed before but no longer includes in visible history.
    // `cli_source` alone is not a session universe: host Copilot and an
    // in-distro Copilot both stamp `Some(Copilot)` while listing disjoint
    // sessions, so a set-difference against the whole registry would have each
    // one delete the other's rows on every poll, forever.
    let (prunable_ids, previously_listed): (std::collections::HashSet<String>, _) = {
        let mut ever = subject.listed_ever.lock().await;
        if let Some(catalog) = catalog.as_ref() {
            if let Some(previous) = catalog
                .inventories
                .get(&subject.resolved_agent_id.to_ascii_lowercase())
            {
                ever.extend(previous.iter().cloned());
            }
        }
        // A full inference inventory may have populated rows beyond page one.
        // A later ordinary first-page refresh cannot prove those rows deleted.
        let mut prunable: HashSet<_> = if refresh.query.last_response_complete() {
            ever.difference(&listed_ids).cloned().collect()
        } else {
            HashSet::new()
        };
        // An explicitly untitled row is rejected even when later pages are unknown.
        prunable.extend(
            inference_inventory
                .iter()
                .map(|row| row.session_id.to_string())
                .filter(|id| !listed_ids.contains(id)),
        );
        let previous = ever.clone();
        ever.extend(
            inference_inventory
                .iter()
                .map(|row| row.session_id.to_string()),
        );
        if let Some(catalog) = catalog.as_mut() {
            catalog
                .inventories
                .insert(subject.resolved_agent_id.to_ascii_lowercase(), ever.clone());
            if refresh.query.last_response_complete() {
                if let Some(binding) = catalog
                    .bindings
                    .get_mut(&subject.resolved_agent_id.to_ascii_lowercase())
                {
                    binding.needs_complete_inventory = false;
                }
            }
        }
        (prunable, previous)
    };

    // Snapshot once; compute existing ids for the add pass and reconcile the
    // terminal Class-B rows in the same pass.
    let snapshot = state.registry.snapshot().await;
    let existing: std::collections::HashSet<crate::session_registry::SessionIdentity> = snapshot
        .iter()
        .map(crate::session_registry::SessionIdentity::from_info)
        .collect();

    let listing_completed_at_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;
    // Partial pages retain first-list evidence but never establish uniqueness.
    let mut changed = state
        .registry
        .enrich_native_from_listing(
            subject.resolved_agent_id,
            &subject.source.session_location(),
            &inference_inventory,
            &previously_listed,
            listing_started_at_ms,
            listing_completed_at_ms,
            refresh.query.last_response_complete(),
        )
        .await;

    // Add: newly-listed sessions not already in the registry.
    for s in &rows {
        let info = crate::session_registry::agent_session_to_session_info(s);
        if !existing.contains(&crate::session_registry::SessionIdentity::from_info(&info)) {
            state.registry.upsert_if_absent(info).await;
            changed = true;
        }
    }

    // Reconcile: drop terminal Class-B rows the agent no longer lists.
    // `remove_if` re-checks staleness on the *current* row under the registry
    // lock, so a row a hook/watcher flips live between the snapshot above and
    // the remove below is never deleted out from under that update.
    for row in &snapshot {
        if !row_belongs_to_subject(row, subject.resolved_agent_id, subject.source)
            || !is_stale_host_history_row(row, &prunable_ids, listing_cli)
        {
            continue;
        }
        let identity = crate::session_registry::SessionIdentity::from_info(row);
        let removed = state
            .registry
            .remove_identity_if(&identity, &|cur| {
                row_belongs_to_subject(cur, subject.resolved_agent_id, subject.source)
                    && is_stale_host_history_row(cur, &prunable_ids, listing_cli)
            })
            .await;
        if removed.is_some() {
            tracing::info!(
                target: "master_history",
                key = %row.session_id.0,
                cli = ?listing_cli,
                "reconcile: dropped history row no longer in session/list"
            );
            changed = true;
        }
    }

    if refresh_titles_from_listing_owned(
        &*state.registry,
        &titles_from_listing(subject.cli_source, &sessions),
        listing_cli,
        Some((subject.resolved_agent_id, subject.source)),
    )
    .await
    {
        changed = true;
    }

    if host_acp_cwd {
        for session in &sessions {
            let Some(key) = crate::session_registry::HistoryRowKey::new(
                subject.resolved_agent_id,
                crate::agent_sessions::SessionLocation::Host,
                session.session_id.to_string(),
                None,
            ) else {
                continue;
            };
            let identity = crate::session_registry::SessionIdentity {
                session_id: session.session_id.clone(),
                history_key: Some(key),
            };
            let Some(revision) = prior_rows.get(&identity) else {
                continue;
            };
            if state
                .registry
                .adopt_acp_cwd_identity(&identity, *revision, subject.owner_id, session.cwd.clone())
                .await
            {
                changed = true;
            }
        }
        if listing_complete {
            for (identity, revision) in &prior_rows {
                if !first_page_ids.contains(identity.session_id.0.as_ref())
                    && state
                        .registry
                        .clear_acp_cwd_identity(identity, *revision)
                        .await
                {
                    changed = true;
                }
            }
        }
    }

    Ok((changed, rows.len()))
}

/// Adopt `titles` (session_id → the listing agent's own `session/list` title)
/// for every registry row that agent owns, replacing a stale real title rather
/// than only filling a synthetic one. Returns true if any row changed.
///
/// Production refreshes also qualify provider and execution source: raw IDs may
/// collide across Host, WSL, and custom providers.
///
/// [`crate::session_registry::SessionRegistry::adopt_agent_title`] overwrites
/// whatever it is handed, so every candidate is re-checked with
/// [`crate::session_registry::title_is_displayable`] here, at the point of
/// mutation, and not only where [`titles_from_listing`] builds the map. The
/// row's own `cli_source` is the stamp to check against when it has one — it
/// is the CLI that actually produced the session — falling back to
/// `listing_cli` for a row `row_refreshable_by_connected_agent` admitted while
/// unstamped. Without that fallback an unstamped row would skip the
/// provider-specific placeholder check entirely and adopt, say, OpenCode's
/// `New session - <timestamp>`; the candidate came from the listing agent, so
/// that agent's provider is the right rule to judge it by.
#[cfg(test)]
async fn refresh_titles_from_listing(
    reg: &dyn crate::session_registry::SessionRegistry,
    titles: &std::collections::HashMap<String, String>,
    listing_cli: Option<&crate::agent_sessions::CliSource>,
    agent: Option<&AgentCli>,
) -> bool {
    refresh_titles_from_listing_owned(
        reg,
        titles,
        listing_cli,
        agent.map(|agent| (agent.resolved_agent_id.as_str(), &agent.source)),
    )
    .await
}

async fn refresh_titles_from_listing_owned(
    reg: &dyn crate::session_registry::SessionRegistry,
    titles: &std::collections::HashMap<String, String>,
    listing_cli: Option<&crate::agent_sessions::CliSource>,
    owner: Option<(&str, &crate::agent_source::AgentSource)>,
) -> bool {
    if titles.is_empty() {
        return false;
    }
    let mut changed = false;
    for row in reg.snapshot().await {
        if !row_refreshable_by_connected_agent(&row, listing_cli)
            || owner.is_some_and(|(id, source)| !row_belongs_to_subject(&row, id, source))
        {
            continue;
        }
        let Some(title) = titles.get(row.session_id.0.as_ref()) else {
            continue;
        };
        let judging_cli = row.cli_source.as_ref().or(listing_cli);
        if !crate::session_registry::title_is_displayable(judging_cli, title) {
            continue;
        }
        if reg
            .adopt_agent_title_identity(
                &crate::session_registry::SessionIdentity::from_info(&row),
                title,
            )
            .await
        {
            // The title itself is user content (a chat summary), so log only
            // the identity of the row that changed.
            tracing::info!(
                target: "master_history",
                key = %row.session_id.0,
                cli = ?listing_cli,
                "title refresh: adopted updated session/list title"
            );
            changed = true;
        }
    }
    changed
}

/// Whether a registry row is stale history to drop during reconcile:
/// a terminal (Historical / Ended) shell row belonging to
/// `listing_cli` whose id is in `prunable_ids` — previously listed IDs absent
/// from a complete inventory, or observed entries rejected by the title filter.
/// Live rows (Working / Idle) and agent panes (ACP-driven) are never reconciled away.
/// The caller must additionally enforce exact provider, source, and universe
/// ownership with `row_belongs_to_agent`, including for WSL. Pure for unit testing.
///
/// Two guards, and both are load-bearing:
///
/// * `listing_cli` keeps a multi-agent master (and the machine-wide,
///   cross-CLI file watcher) honest — an agent enumerates only its OWN
///   sessions, so its listing is no authority over another CLI's rows.
///   Deliberately stricter than [`row_refreshable_by_connected_agent`], which
///   governs a *non-destructive* title upgrade: pruning requires both sides
///   known and equal, so an unstamped row is kept rather than deleted by
///   whichever agent polls first.
/// * `prunable_ids` is scoped to what the listing agent itself has seen,
///   because `CliSource` is NOT a session universe: host Copilot and an
///   in-distro (WSL) Copilot both stamp `Some(Copilot)` while listing disjoint
///   sessions. A plain "not in the current listing" test would have each drop
///   the other's rows on every 5 s poll while the other re-added them.
fn is_stale_host_history_row(
    row: &crate::session_registry::SessionInfo,
    prunable_ids: &std::collections::HashSet<String>,
    listing_cli: Option<&crate::agent_sessions::CliSource>,
) -> bool {
    use crate::agent_sessions::{AgentStatus, SessionOrigin};
    if row.origin == Some(SessionOrigin::AgentPane) {
        return false;
    }
    let terminal = matches!(
        row.status,
        Some(AgentStatus::Historical) | Some(AgentStatus::Ended)
    );
    if !terminal {
        return false;
    }
    if listing_cli.is_none() || row.cli_source.as_ref() != listing_cli {
        return false;
    }
    prunable_ids.contains(row.session_id.0.as_ref())
}

/// Seed + reconcile `agent`'s history against its own `session/list`,
/// broadcasting when anything changed. Returns the listed count.
#[cfg(test)]
async fn seed_host_and_broadcast(state: &MasterStateInner, agent: &AgentCli) -> Option<usize> {
    refresh_agent_history(state, agent).await
}

fn row_belongs_to_subject(
    row: &crate::session_registry::SessionInfo,
    resolved_agent_id: &str,
    source: &crate::agent_source::AgentSource,
) -> bool {
    row.location == source.session_location()
        && row.session_universe.is_none()
        && row
            .history_row_key()
            .is_some_and(|key| key.provider_id.eq_ignore_ascii_case(resolved_agent_id))
}

fn row_belongs_to_agent(row: &crate::session_registry::SessionInfo, agent: &AgentCli) -> bool {
    row_belongs_to_subject(row, &agent.resolved_agent_id, &agent.source)
}

async fn refresh_agent_history(state: &MasterStateInner, agent: &AgentCli) -> Option<usize> {
    if agent
        .history_refresh
        .retired
        .load(std::sync::atomic::Ordering::Acquire)
    {
        return None;
    }
    let shared_source = state
        .history_sources
        .lock()
        .await
        .get(&agent.cmd_key)
        .cloned()
        .filter(|source| {
            !source
                .history_refresh
                .retired
                .load(std::sync::atomic::Ordering::Acquire)
        });
    if let Some(source) = shared_source {
        return refresh_history_subject(state, &source.history_subject()).await;
    }
    refresh_history_subject(state, &agent.history_subject()).await
}

async fn refresh_history_subject(
    state: &MasterStateInner,
    subject: &HistorySubject<'_>,
) -> Option<usize> {
    use std::sync::atomic::Ordering;
    if subject.history_refresh.retired.load(Ordering::Acquire)
        || !subject.supports_list_capability
        || !subject
            .history_refresh
            .supports_list
            .load(Ordering::Acquire)
    {
        return None;
    }
    let mut epoch_before = (*subject.source == crate::agent_source::AgentSource::Host)
        .then(|| state.startup_registry.current_retry_epoch(subject.cmd_key));
    let generation = subject.history_refresh.generation.load(Ordering::Acquire);
    let mut refresh = subject.history_refresh.gate.lock().await;
    if subject.history_refresh.retired.load(Ordering::Acquire) {
        return None;
    }
    let mut reopened_for_retry = false;
    if *subject.source == crate::agent_source::AgentSource::Host
        && !refresh.query.in_flight()
        && refresh.query.recovery_paused()
    {
        let latest_epoch = state.startup_registry.current_retry_epoch(subject.cmd_key);
        epoch_before = Some(latest_epoch);
        let mut retries = state.history_discovery_retries.lock().await;
        let recorded = retries
            .get(subject.cmd_key)
            .map_or(0, |retry| retry.retry_epoch);
        if latest_epoch > recorded {
            retries
                .entry(subject.cmd_key.to_string())
                .or_default()
                .observe_retry_epoch(latest_epoch);
            drop(retries);
            refresh.retry_paused_history();
            refresh.next_refresh_at = None;
            reopened_for_retry = true;
        }
    }
    // Manual, event and timer requests share the same in-flight operation.
    // Only an actual response or confirmed process exit releases its slot.
    // Waiters share the completed refresh rather than queueing another ACP call.
    if (!reopened_for_retry
        && subject.history_refresh.generation.load(Ordering::Acquire) != generation)
        || (!refresh.query.in_flight()
            && refresh
                .next_refresh_at
                .is_some_and(|at| at > tokio::time::Instant::now()))
    {
        return refresh.last_count;
    }
    if !refresh.query.in_flight() {
        subject
            .history_refresh
            .refresh_requested
            .store(false, Ordering::Release);
    }
    let result = sync_host_history_subject(state, subject, &mut refresh).await;
    if !subject
        .history_refresh
        .supports_list
        .load(Ordering::Acquire)
    {
        refresh.failures = 0;
        refresh.next_refresh_at = None;
        state
            .history_discovery_errors
            .lock()
            .await
            .remove(subject.cmd_key);
        state
            .history_discovery_retries
            .lock()
            .await
            .remove(subject.cmd_key);
        *subject.history_refresh.failure.lock().await = None;
        drop(refresh);
        let status_changed = update_history_sync_status(state).await;
        if status_changed {
            broadcast_ext_to_helpers(
                state,
                crate::session_registry::build_sessions_changed_notification(),
            )
            .await;
        }
        return None;
    }
    let current_epoch = (*subject.source == crate::agent_source::AgentSource::Host)
        .then(|| state.startup_registry.current_retry_epoch(subject.cmd_key));
    let catalog = if uses_custom_acp_catalog_for(subject.resolved_agent_id, subject.source) {
        let catalog = state.custom_agent_commands.lock().await;
        if catalog
            .permit_for(
                subject.resolved_agent_id,
                subject.source,
                subject.cmd_key,
                subject.history_refresh,
                state,
            )
            .is_none_or(|(epoch, _)| Some(epoch) != refresh.catalog_epoch)
        {
            return None;
        }
        Some(catalog)
    } else {
        None
    };
    if result.is_ok() {
        refresh.failures = 0;
        refresh.next_refresh_at = Some(tokio::time::Instant::now() + HISTORY_REFRESH_INTERVAL);
        state
            .history_discovery_retries
            .lock()
            .await
            .remove(subject.cmd_key);
    } else if *subject.source == crate::agent_source::AgentSource::Host
        && !refresh.query.in_flight()
        && refresh.query.recovery_paused()
    {
        let recorded_retry_epoch = state
            .history_discovery_retries
            .lock()
            .await
            .get(subject.cmd_key)
            .map(|retry| retry.retry_epoch);
        let retry_advanced = current_epoch.is_some_and(|epoch| {
            epoch_before.is_some_and(|before| epoch > before)
                || recorded_retry_epoch.is_some_and(|recorded| epoch > recorded)
        });
        if retry_advanced {
            refresh.retry_paused_history();
            refresh.next_refresh_at = None;
            if let Some(epoch) = current_epoch {
                let mut retries = state.history_discovery_retries.lock().await;
                let retry = retries.entry(subject.cmd_key.to_string()).or_default();
                retry.observe_retry_epoch(epoch);
            }
        } else {
            let delay = refresh.record_failure();
            refresh.next_refresh_at = Some(tokio::time::Instant::now() + delay);
            if let Some(epoch) = current_epoch.or(epoch_before) {
                let mut retries = state.history_discovery_retries.lock().await;
                let retry = retries.entry(subject.cmd_key.to_string()).or_default();
                retry.observe_retry_epoch(epoch);
                retry.startup_exhausted = true;
                retry.next_refresh_at = refresh.next_refresh_at;
            }
        }
    } else {
        let delay = if refresh.query.in_flight() {
            std::time::Duration::ZERO
        } else {
            refresh.record_failure()
        };
        refresh.next_refresh_at = Some(tokio::time::Instant::now() + delay);
        if *subject.source == crate::agent_source::AgentSource::Host && !refresh.query.in_flight() {
            if let Some(epoch) = current_epoch.or(epoch_before) {
                let mut retries = state.history_discovery_retries.lock().await;
                let retry = retries.entry(subject.cmd_key.to_string()).or_default();
                retry.observe_retry_epoch(epoch);
                retry.failures = refresh.failures;
                retry.next_refresh_at = refresh.next_refresh_at;
            }
        }
    }
    refresh.last_count = result.ok().map(|(_, count)| count);
    {
        let mut discovery_errors = state.history_discovery_errors.lock().await;
        match result {
            Ok(_) => {
                discovery_errors.remove(subject.cmd_key);
            }
            Err(failure) => {
                if let Some(previous) = discovery_errors.get_mut(subject.cmd_key) {
                    *previous = failure;
                }
            }
        }
    }
    *subject.history_refresh.failure.lock().await = result.err();
    subject
        .history_refresh
        .generation
        .fetch_add(1, Ordering::Release);
    drop(catalog);
    drop(refresh);
    if result.is_ok() {
        settle_prompted_agent_pane_titles(state, subject).await;
    }
    let status_changed = update_history_sync_status(state).await;
    if status_changed || result.is_ok_and(|(changed, _)| changed) {
        broadcast_ext_to_helpers(
            state,
            crate::session_registry::build_sessions_changed_notification(),
        )
        .await;
    }
    result.ok().map(|(_, count)| count)
}

async fn update_history_sync_status(state: &MasterStateInner) -> bool {
    use crate::session_registry::HistoryLoadStatus;
    use std::sync::atomic::Ordering;
    if state.history_status.borrow().status == HistoryLoadStatus::Loading
        || state.history_discovery_state.load(Ordering::Acquire) != 0
        || state
            .history_discovery_pending_steps
            .load(Ordering::Acquire)
            != 0
    {
        return false;
    }
    publish_history_sync_status(state).await
}

async fn publish_history_sync_status(state: &MasterStateInner) -> bool {
    use std::sync::atomic::Ordering;

    let _publication = state.history_status_gate.lock().await;
    if state.history_status.borrow().status == crate::session_registry::HistoryLoadStatus::Loading
        && state
            .history_discovery_pending_steps
            .load(Ordering::Acquire)
            != 0
    {
        return false;
    }
    let mut failures: Vec<_> = state
        .history_discovery_errors
        .lock()
        .await
        .values()
        .copied()
        .collect();
    let mut seen_keys = HashSet::new();
    let mut has_successful_agent = false;

    let history_sources: Vec<_> = state
        .history_sources
        .lock()
        .await
        .values()
        .cloned()
        .collect();
    for source in history_sources {
        seen_keys.insert(source.cmd_key.clone());
        if uses_custom_acp_catalog_for(&source.resolved_agent_id, &source.source)
            && state
                .custom_agent_commands
                .lock()
                .await
                .permit_for(
                    &source.resolved_agent_id,
                    &source.source,
                    &source.cmd_key,
                    &source.history_refresh,
                    state,
                )
                .is_none()
        {
            continue;
        }
        if let Some(failure) = *source.history_refresh.failure.lock().await {
            failures.push(failure);
        } else if !source.history_refresh.retired.load(Ordering::Acquire)
            && source.history_refresh.supports_list.load(Ordering::Acquire)
            && source.history_refresh.generation.load(Ordering::Acquire) != 0
        {
            has_successful_agent = true;
        }
    }

    let agents: Vec<_> = state
        .agents
        .lock()
        .await
        .values()
        .filter_map(|cell| cell.get().cloned())
        .collect();
    for agent in agents {
        if !seen_keys.insert(agent.cmd_key.clone()) {
            continue;
        }
        if uses_custom_acp_catalog(&agent)
            && state
                .custom_agent_commands
                .lock()
                .await
                .permit(&agent, state)
                .is_none()
        {
            continue;
        }
        if let Some(failure) = *agent.history_refresh.failure.lock().await {
            failures.push(failure);
        } else if !agent.history_refresh.retired.load(Ordering::Acquire)
            && agent.history_refresh.supports_list.load(Ordering::Acquire)
            && agent.history_refresh.generation.load(Ordering::Acquire) != 0
        {
            // Initialization alone is not a successful listing, but an empty
            // session/list response is sufficient to keep the sidebar usable.
            has_successful_agent = true;
        }
    }
    let status = history_sync_status(&failures, has_successful_agent);
    state.history_status.send_if_modified(|current| {
        if *current == status {
            return false;
        }
        *current = status;
        true
    })
}

fn history_sync_status(
    failures: &[HistoryRefreshFailure],
    has_successful_agent: bool,
) -> HistorySyncStatus {
    use crate::session_registry::{HistoryErrorKind, HistoryLoadStatus};
    if failures.is_empty() || has_successful_agent {
        return HistoryLoadStatus::Ready.into();
    }
    HistorySyncStatus {
        status: HistoryLoadStatus::Error,
        error_kind: failures
            .iter()
            .all(|failure| *failure == HistoryRefreshFailure::Timeout)
            .then_some(HistoryErrorKind::Timeout),
    }
}

#[derive(Clone, Default)]
struct PromptedTitleWatch {
    in_flight_prompts: usize,
    first_adopted_title: Option<String>,
    deadline: Option<tokio::time::Instant>,
}

const AGENT_PANE_TITLE_SETTLE_WINDOW: std::time::Duration = std::time::Duration::from_secs(15);

async fn settle_prompted_agent_pane_titles(state: &MasterStateInner, subject: &HistorySubject<'_>) {
    let has_watches = !state.prompted_agent_pane_sessions.lock().await.is_empty();
    if !has_watches {
        return;
    }
    let snapshot = state.registry.snapshot().await;
    let now = tokio::time::Instant::now();
    let mut watches = state.prompted_agent_pane_sessions.lock().await;
    for row in &snapshot {
        if row.origin != Some(crate::agent_sessions::SessionOrigin::AgentPane)
            || !row_belongs_to_subject(row, subject.resolved_agent_id, subject.source)
            || crate::session_registry::title_is_synthetic(row)
        {
            continue;
        }
        let Some(watch) = watches.get_mut(&row.session_id) else {
            continue;
        };
        let active_turn = watch.in_flight_prompts > 0
            || matches!(
                row.status,
                Some(
                    crate::agent_sessions::AgentStatus::Working
                        | crate::agent_sessions::AgentStatus::Attention
                )
            );
        if active_turn {
            watch.first_adopted_title = row.title.clone();
            // Keep extending the settle deadline while the turn is active so
            // long-running turns always receive a full post-turn window.
            watch.deadline =
                (watch.in_flight_prompts == 0).then_some(now + AGENT_PANE_TITLE_SETTLE_WINDOW);
            continue;
        }
        match watch.first_adopted_title.as_deref() {
            None => {
                watch.first_adopted_title = row.title.clone();
                watch.deadline = Some(now + AGENT_PANE_TITLE_SETTLE_WINDOW);
            }
            Some(first) if Some(first) != row.title.as_deref() => {
                watches.remove(&row.session_id);
            }
            Some(_) => {
                let deadline = *watch
                    .deadline
                    .get_or_insert(now + AGENT_PANE_TITLE_SETTLE_WINDOW);
                if now >= deadline {
                    watches.remove(&row.session_id);
                }
            }
        }
    }
}

async fn subject_needs_active_polling(
    state: &MasterStateInner,
    subject: &HistorySubject<'_>,
    snapshot: &[crate::session_registry::SessionInfo],
    prompted_sessions: &HashMap<acp::schema::v1::SessionId, PromptedTitleWatch>,
) -> bool {
    use crate::agent_sessions::{AgentStatus, SessionOrigin};
    if subject
        .history_refresh
        .gate
        .try_lock()
        .map_or(true, |refresh| refresh.query.in_flight())
    {
        return true;
    }
    if state
        .registry
        .has_active_unbound_native_pane(
            subject.resolved_agent_id,
            &subject.source.session_location(),
        )
        .await
        || state
            .registry
            .has_pending_native_inference(
                subject.resolved_agent_id,
                &subject.source.session_location(),
            )
            .await
    {
        return true;
    }
    if uses_custom_acp_catalog_for(subject.resolved_agent_id, subject.source)
        && state
            .custom_agent_commands
            .lock()
            .await
            .bindings
            .get(&subject.resolved_agent_id.to_ascii_lowercase())
            .is_some_and(|binding| binding.needs_complete_inventory)
    {
        return true;
    }
    snapshot.iter().any(|row| {
        if !row_belongs_to_subject(row, subject.resolved_agent_id, subject.source) {
            return false;
        }
        if !matches!(
            row.status,
            Some(AgentStatus::Working | AgentStatus::Idle | AgentStatus::Attention)
        ) {
            return false;
        }
        if row.origin != Some(SessionOrigin::AgentPane) {
            return true;
        }
        row.status == Some(AgentStatus::Working)
            || prompted_sessions.get(&row.session_id).is_some_and(|watch| {
                watch.in_flight_prompts > 0
                    || crate::session_registry::title_is_synthetic(row)
                    || watch.first_adopted_title.is_none()
                    || (watch.first_adopted_title.as_deref() == row.title.as_deref()
                        && watch
                            .deadline
                            .is_some_and(|deadline| tokio::time::Instant::now() < deadline))
            })
    })
}

async fn evict_idle_chat_agents(state: &MasterStateInner) {
    let candidates: Vec<(AgentCmdKey, AgentCell, Arc<AgentCli>)> = {
        let agents = state.agents.lock().await;
        agents
            .iter()
            .filter(|(key, cell)| !key.starts_with("model:") && !agent_cell_is_retired(state, cell))
            .filter_map(|(key, cell)| {
                cell.get()
                    .cloned()
                    .map(|agent| (key.clone(), Arc::clone(cell), agent))
            })
            .collect()
    };

    for (key, cell, agent) in candidates {
        let helpers_empty = agent.bound_helpers.lock().await.is_empty();
        let has_live_route = !helpers_empty
            || state
                .session_to_helper
                .lock()
                .await
                .iter_qualified()
                .any(|(route_key, _)| route_key.agent_instance_id == agent.instance_id);
        let has_orphans = has_live_route
            || state
                .orphaned_tabs
                .lock()
                .await
                .values()
                .any(|(orphan_key, _, _)| orphan_key == &key)
            || state
                .orphaned_sessions
                .lock()
                .await
                .get(&key)
                .is_some_and(|sessions| !sessions.is_empty());
        if has_orphans {
            state
                .agent_unbound_since
                .lock()
                .await
                .remove(&agent.instance_id);
            continue;
        }
        let now = tokio::time::Instant::now();
        let idle_elapsed = {
            let mut unbound = state.agent_unbound_since.lock().await;
            let since = *unbound.entry(agent.instance_id).or_insert(now);
            now.saturating_duration_since(since)
        };
        if idle_elapsed < CHAT_AGENT_IDLE_TTL {
            continue;
        }
        let evicted = {
            let mut agents = state.agents.lock().await;
            let matches_cell = agents
                .get(&key)
                .is_some_and(|current| Arc::ptr_eq(current, &cell))
                && cell
                    .get()
                    .is_some_and(|current| current.instance_id == agent.instance_id);
            if !matches_cell || !agent.bound_helpers.lock().await.is_empty() {
                false
            } else {
                let orphaned_tabs = state.orphaned_tabs.lock().await;
                let orphaned_sessions = state.orphaned_sessions.lock().await;
                let still_has_orphans = orphaned_tabs
                    .values()
                    .any(|(orphan_key, _, _)| orphan_key == &key)
                    || orphaned_sessions
                        .get(&key)
                        .is_some_and(|sessions| !sessions.is_empty());
                drop(orphaned_sessions);
                drop(orphaned_tabs);
                let live_route_now = state
                    .session_to_helper
                    .lock()
                    .await
                    .iter_qualified()
                    .any(|(route_key, _)| route_key.agent_instance_id == agent.instance_id);
                let still_expired = state
                    .agent_unbound_since
                    .lock()
                    .await
                    .get(&agent.instance_id)
                    .is_some_and(|since| {
                        tokio::time::Instant::now().saturating_duration_since(*since)
                            >= CHAT_AGENT_IDLE_TTL
                    });
                if still_has_orphans || live_route_now || !still_expired {
                    false
                } else {
                    agents.remove(&key).is_some()
                }
            }
        };
        if evicted {
            state
                .agent_unbound_since
                .lock()
                .await
                .remove(&agent.instance_id);
            state
                .agent_authentication
                .lock()
                .await
                .remove(&agent.instance_id);
            let mut transfer_source: Option<Arc<HistorySource>> = None;
            if !key.starts_with("model:")
                && agent
                    .cached_init_resp
                    .agent_capabilities
                    .session_capabilities
                    .list
                    .is_some()
            {
                if let Some(target) = agent.history_refresh.target.get() {
                    state
                        .history_queries
                        .lock()
                        .await
                        .entry(key.clone())
                        .or_insert_with(|| Arc::clone(&agent.history_refresh.gate));
                    let source = ensure_history_source_with_binding(
                        state,
                        &key,
                        &agent.resolved_agent_id,
                        &target.command,
                        &agent.source,
                        target.provider.clone(),
                        target.command_intent,
                    )
                    .await;
                    let seen = agent.listed_ever.lock().await.clone();
                    source.listed_ever.lock().await.extend(seen);
                    transfer_source = Some(source);
                }
            }
            tracing::info!(
                target: "master",
                agent = %key,
                idle_secs = CHAT_AGENT_IDLE_TTL.as_secs(),
                "evicting idle unbound chat agent CLI"
            );
            agent.conn.shutdown();
            let first_retirement = mark_history_refresh_retired(&agent.history_refresh).await;
            if let Some(source) = transfer_source {
                let mut transfer_deferred = false;
                if let Ok(mut refresh) = source.history_refresh.gate.try_lock() {
                    if refresh.owner == Some(agent.instance_id) {
                        refresh.owner = Some(source.source_id);
                    }
                } else {
                    transfer_deferred = true;
                }
                if transfer_deferred {
                    let retired_owner = agent.instance_id;
                    tokio::spawn(async move {
                        let mut refresh = source.history_refresh.gate.lock().await;
                        if refresh.owner == Some(retired_owner) {
                            if source
                                .history_refresh
                                .retired
                                .load(std::sync::atomic::Ordering::Acquire)
                            {
                                if let Err(error) = refresh.query.stop().await {
                                    tracing::error!(
                                        target: "master_history",
                                        %error,
                                        "retired history process cleanup failed; replacement remains gated"
                                    );
                                }
                            } else {
                                refresh.owner = Some(source.source_id);
                            }
                        }
                    });
                }
            } else if first_retirement {
                tokio::spawn(async move {
                    let mut refresh = agent.history_refresh.gate.lock().await;
                    if refresh.owner == Some(agent.instance_id) {
                        if let Err(error) = refresh.query.stop().await {
                            tracing::error!(
                                target: "master_history",
                                %error,
                                "retired history process cleanup failed; replacement remains gated"
                            );
                        }
                    }
                });
            }
        }
    }
}

fn start_history_refresh_loop(state: &Arc<MasterStateInner>) {
    let catalog_state = Arc::downgrade(state);
    tokio::task::spawn_local(async move {
        let mut ticks = tokio::time::interval(HISTORY_REFRESH_INTERVAL);
        ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            ticks.tick().await;
            let Some(state) = catalog_state.upgrade() else {
                break;
            };
            let bindings_changed = refresh_custom_agent_catalog(&state).await;
            let status_changed = update_history_sync_status(&state).await;
            if bindings_changed || status_changed {
                broadcast_ext_to_helpers(
                    &state,
                    crate::session_registry::build_sessions_changed_notification(),
                )
                .await;
            }
            if bindings_changed {
                let state = Arc::clone(&state);
                tokio::task::spawn_local(async move {
                    let commands = state.custom_agent_commands.lock().await.commands();
                    let ids: Vec<_> = commands.keys().map(String::as_str).collect();
                    refresh_host_history_agents(&state, &ids).await;
                });
            }
        }
    });
    let weak = Arc::downgrade(state);
    tokio::task::spawn_local(async move {
        let mut ticks = tokio::time::interval(HISTORY_REFRESH_INTERVAL);
        ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        ticks.tick().await;
        loop {
            ticks.tick().await;
            let Some(state) = weak.upgrade() else { break };
            evict_idle_chat_agents(&state).await;
            retry_failed_host_history_discovery(&state).await;

            let history_sources: Vec<_> = state
                .history_sources
                .lock()
                .await
                .values()
                .cloned()
                .collect();
            let agents: Vec<_> = state
                .agents
                .lock()
                .await
                .values()
                .filter(|cell| !agent_cell_is_retired(&state, cell))
                .filter_map(|cell| cell.get().cloned())
                .collect();
            let snapshot = state.registry.snapshot().await;
            let prompted = state.prompted_agent_pane_sessions.lock().await.clone();

            let mut source_keys = HashSet::new();
            for source in history_sources {
                source_keys.insert(source.cmd_key.clone());
                let subject = source.history_subject();
                if subject_needs_active_polling(&state, &subject, &snapshot, &prompted).await {
                    start_history_source_worker(&state, &source);
                } else if let Ok(mut refresh) = source.history_refresh.gate.try_lock() {
                    if let Err(error) = refresh.query.evict_if_idle(HISTORY_PROCESS_IDLE_TTL).await
                    {
                        tracing::warn!(target: "master_history", %error, "idle history process cleanup failed");
                    }
                }
            }
            for agent in agents {
                if source_keys.contains(&agent.cmd_key) {
                    continue;
                }
                let subject = agent.history_subject();
                if subject_needs_active_polling(&state, &subject, &snapshot, &prompted).await {
                    start_agent_history_worker(&state, &agent);
                } else if let Ok(mut refresh) = agent.history_refresh.gate.try_lock() {
                    if let Err(error) = refresh.query.evict_if_idle(HISTORY_PROCESS_IDLE_TTL).await
                    {
                        tracing::warn!(target: "master_history", %error, "idle history process cleanup failed");
                    }
                }
            }
        }
    });
}

fn request_history_source_refresh(state: &Arc<MasterStateInner>, source: &Arc<HistorySource>) {
    source
        .history_refresh
        .refresh_requested
        .store(true, std::sync::atomic::Ordering::SeqCst);
    start_history_source_worker(state, source);
}

fn request_agent_history_refresh(state: &Arc<MasterStateInner>, agent: &Arc<AgentCli>) {
    agent
        .history_refresh
        .refresh_requested
        .store(true, std::sync::atomic::Ordering::SeqCst);
    start_agent_history_worker(state, agent);
}

fn start_history_source_worker(state: &Arc<MasterStateInner>, source: &Arc<HistorySource>) {
    use std::sync::atomic::Ordering;
    if source.history_refresh.retired.load(Ordering::Acquire)
        || !source.history_refresh.supports_list.load(Ordering::Acquire)
        || source
            .history_refresh
            .worker_started
            .swap(true, Ordering::AcqRel)
    {
        return;
    }
    let state = Arc::downgrade(state);
    let source = Arc::clone(source);
    struct WorkerOwnership(Arc<HistorySource>, bool);
    impl Drop for WorkerOwnership {
        fn drop(&mut self) {
            if !self.1 {
                self.0
                    .history_refresh
                    .worker_started
                    .store(false, Ordering::Release);
            }
        }
    }
    let ownership = WorkerOwnership(Arc::clone(&source), false);
    tokio::spawn(async move {
        let mut ownership = ownership;
        let mut checked_initial = false;
        let mut initial_discovery_worker = false;
        loop {
            let Some(state) = state.upgrade() else { break };
            if uses_custom_acp_catalog_for(&source.resolved_agent_id, &source.source)
                && state
                    .custom_agent_commands
                    .lock()
                    .await
                    .permit_for(
                        &source.resolved_agent_id,
                        &source.source,
                        &source.cmd_key,
                        &source.history_refresh,
                        &state,
                    )
                    .is_none()
            {
                break;
            }
            if source.history_refresh.retired.load(Ordering::Acquire)
                || !source.history_refresh.supports_list.load(Ordering::Acquire)
            {
                break;
            }
            if !checked_initial {
                checked_initial = true;
                initial_discovery_worker = source
                    .history_refresh
                    .gate
                    .lock()
                    .await
                    .last_count
                    .is_none();
            }
            let subject = source.history_subject();
            refresh_history_subject(&state, &subject).await;
            if source.history_refresh.retired.load(Ordering::Acquire)
                || !source.history_refresh.supports_list.load(Ordering::Acquire)
            {
                break;
            }
            let snapshot = state.registry.snapshot().await;
            let prompted = state.prompted_agent_pane_sessions.lock().await.clone();
            let keep_polling =
                subject_needs_active_polling(&state, &subject, &snapshot, &prompted).await;
            if keep_polling {
                initial_discovery_worker = false;
            }
            let (completed_cleanly, paused) = {
                let mut refresh = source.history_refresh.gate.lock().await;
                let paused = !refresh.query.in_flight() && refresh.query.recovery_paused();
                if paused {
                    source
                        .history_refresh
                        .refresh_requested
                        .store(false, Ordering::Release);
                }
                let completed_cleanly = refresh.last_count.is_some() && !refresh.query.in_flight();
                if (paused || (initial_discovery_worker && !keep_polling && completed_cleanly))
                    && !source
                        .history_refresh
                        .refresh_requested
                        .load(Ordering::Acquire)
                    && refresh.query.has_real_child()
                {
                    if let Err(error) = refresh.query.stop_idle_process().await {
                        tracing::warn!(
                            target: "master_history",
                            %error,
                            "cold-start worker history process cleanup failed"
                        );
                    }
                }
                (completed_cleanly, paused)
            };
            drop(state);
            if paused || (!keep_polling && completed_cleanly) {
                if !source
                    .history_refresh
                    .refresh_requested
                    .load(Ordering::SeqCst)
                {
                    ownership.1 = true;
                    source
                        .history_refresh
                        .worker_started
                        .store(false, Ordering::SeqCst);
                    if !source
                        .history_refresh
                        .refresh_requested
                        .load(Ordering::SeqCst)
                        || source
                            .history_refresh
                            .worker_started
                            .swap(true, Ordering::AcqRel)
                    {
                        break;
                    }
                    ownership.1 = false;
                }
            }
            let next = source
                .history_refresh
                .gate
                .lock()
                .await
                .next_refresh_at
                .unwrap_or_else(tokio::time::Instant::now);
            tokio::select! {
                _ = source.history_refresh.cancelled.cancelled() => break,
                _ = tokio::time::sleep_until(next) => {}
                _ = source.history_refresh.retry_requested.notified() => {}
            }
        }
    });
}

fn start_agent_history_worker(state: &Arc<MasterStateInner>, agent: &Arc<AgentCli>) {
    use std::sync::atomic::Ordering;
    if agent
        .cached_init_resp
        .agent_capabilities
        .session_capabilities
        .list
        .is_none()
        || !agent.history_refresh.supports_list.load(Ordering::Acquire)
        || agent.history_refresh.retired.load(Ordering::Acquire)
        || agent
            .history_refresh
            .worker_started
            .swap(true, Ordering::AcqRel)
    {
        return;
    }
    let state = Arc::downgrade(state);
    let agent = Arc::clone(agent);
    struct WorkerOwnership(Arc<AgentCli>, bool);
    impl Drop for WorkerOwnership {
        fn drop(&mut self) {
            if !self.1 {
                self.0
                    .history_refresh
                    .worker_started
                    .store(false, Ordering::Release);
            }
        }
    }
    let ownership = WorkerOwnership(Arc::clone(&agent), false);
    tokio::spawn(async move {
        let mut ownership = ownership;
        let mut checked_initial = false;
        let mut initial_discovery_worker = false;
        loop {
            let Some(state) = state.upgrade() else { break };
            if uses_custom_acp_catalog(&agent)
                && state
                    .custom_agent_commands
                    .lock()
                    .await
                    .permit(&agent, &state)
                    .is_none()
            {
                break;
            }
            if agent.history_refresh.retired.load(Ordering::Acquire)
                || !agent.history_refresh.supports_list.load(Ordering::Acquire)
            {
                break;
            }
            if !checked_initial {
                checked_initial = true;
                initial_discovery_worker =
                    agent.history_refresh.gate.lock().await.last_count.is_none();
            }
            refresh_agent_history(&state, &agent).await;
            if agent.history_refresh.retired.load(Ordering::Acquire)
                || !agent.history_refresh.supports_list.load(Ordering::Acquire)
            {
                break;
            }
            let subject = agent.history_subject();
            let snapshot = state.registry.snapshot().await;
            let prompted = state.prompted_agent_pane_sessions.lock().await.clone();
            let keep_polling =
                subject_needs_active_polling(&state, &subject, &snapshot, &prompted).await;
            if keep_polling {
                initial_discovery_worker = false;
            }
            let (completed_cleanly, paused) = {
                let mut refresh = agent.history_refresh.gate.lock().await;
                let paused = !refresh.query.in_flight() && refresh.query.recovery_paused();
                if paused {
                    agent
                        .history_refresh
                        .refresh_requested
                        .store(false, Ordering::Release);
                }
                let completed_cleanly = refresh.last_count.is_some() && !refresh.query.in_flight();
                if (paused || (initial_discovery_worker && !keep_polling && completed_cleanly))
                    && !agent
                        .history_refresh
                        .refresh_requested
                        .load(Ordering::Acquire)
                    && refresh.query.has_real_child()
                {
                    if let Err(error) = refresh.query.stop_idle_process().await {
                        tracing::warn!(
                            target: "master_history",
                            %error,
                            "cold-start agent worker history process cleanup failed"
                        );
                    }
                }
                (completed_cleanly, paused)
            };
            drop(state);
            if paused || (!keep_polling && completed_cleanly) {
                if !agent
                    .history_refresh
                    .refresh_requested
                    .load(Ordering::SeqCst)
                {
                    ownership.1 = true;
                    agent
                        .history_refresh
                        .worker_started
                        .store(false, Ordering::SeqCst);
                    if !agent
                        .history_refresh
                        .refresh_requested
                        .load(Ordering::SeqCst)
                        || agent
                            .history_refresh
                            .worker_started
                            .swap(true, Ordering::AcqRel)
                    {
                        break;
                    }
                    ownership.1 = false;
                }
            }
            let next = agent
                .history_refresh
                .gate
                .lock()
                .await
                .next_refresh_at
                .unwrap_or_else(tokio::time::Instant::now);
            tokio::select! {
                _ = agent.history_refresh.cancelled.cancelled() => break,
                _ = tokio::time::sleep_until(next) => {}
                _ = agent.history_refresh.retry_requested.notified() => {}
            }
        }
    });
}

fn host_history_agent_ids(
    allowed_ids: Option<&HashSet<String>>,
    mut is_available: impl FnMut(&str) -> bool,
) -> Vec<&'static str> {
    crate::agent_registry::KNOWN_AGENTS
        .iter()
        // These agents remain selectable, but discovery alone must not prepare or start ACP.
        .filter(|profile| {
            profile.id != crate::agent_registry::GEMINI_AGENT_ID
                && profile.id != crate::agent_registry::ANTIGRAVITY_AGENT_ID
        })
        .filter(|profile| allowed_ids.is_none_or(|ids| ids.contains(profile.id)))
        .filter(|profile| is_available(profile.id))
        .map(|profile| profile.id)
        .collect()
}

async fn ensure_history_source(
    state: &MasterStateInner,
    key: &str,
    agent_id: &str,
    command: &str,
    source: &crate::agent_source::AgentSource,
) -> Arc<HistorySource> {
    ensure_history_source_with_binding(
        state,
        key,
        agent_id,
        command,
        source,
        ProviderBinding::Native,
        CommandIntent::Literal,
    )
    .await
}

async fn ensure_history_source_with_binding(
    state: &MasterStateInner,
    key: &str,
    agent_id: &str,
    command: &str,
    source: &crate::agent_source::AgentSource,
    provider: ProviderBinding,
    command_intent: CommandIntent,
) -> Arc<HistorySource> {
    if let Some(existing) = state.history_sources.lock().await.get(key).cloned() {
        if !existing
            .history_refresh
            .retired
            .load(std::sync::atomic::Ordering::Acquire)
        {
            return existing;
        }
    }
    let gate = state
        .history_queries
        .lock()
        .await
        .entry(key.to_string())
        .or_default()
        .clone();
    let mut sources = state.history_sources.lock().await;
    if let Some(existing) = sources.get(key).cloned() {
        if !existing
            .history_refresh
            .retired
            .load(std::sync::atomic::Ordering::Acquire)
        {
            return existing;
        }
    }
    let created = Arc::new(HistorySource {
        source_id: AgentInstanceId::new_v4(),
        cmd_key: key.to_string(),
        resolved_agent_id: agent_id.to_string(),
        cli_source: crate::agent_sessions::CliSource::from_agent_id(agent_id),
        source: source.clone(),
        history_refresh: AgentHistoryRefresh {
            gate,
            ..Default::default()
        },
        listed_ever: Mutex::new(HashSet::new()),
    });
    let _ = created.history_refresh.target.set(history::HistoryTarget {
        command: command.to_string(),
        agent_id: agent_id.to_string(),
        source: source.clone(),
        provider,
        command_intent,
    });
    sources.insert(key.to_string(), Arc::clone(&created));
    created
}

async fn refresh_host_history_agents(state: &Arc<MasterStateInner>, agent_ids: &[&str]) -> bool {
    let mut all_succeeded = true;
    for &agent_id in agent_ids {
        let (command, catalog_epoch) = if agent_id.starts_with("custom:") {
            let catalog = state.custom_agent_commands.lock().await;
            let Some(binding) = catalog.bindings.get(agent_id) else {
                continue;
            };
            (binding.command.clone(), Some(binding.epoch))
        } else {
            (host_history_agent_command(state, agent_id).await, None)
        };
        let key = agent_cmd_key(
            &command,
            Some(agent_id),
            &crate::agent_source::AgentSource::Host,
        );
        let current_catalog_epoch = |catalog: &CustomAcpCatalog| {
            catalog_epoch.is_none_or(|epoch| {
                catalog
                    .bindings
                    .get(agent_id)
                    .is_some_and(|binding| binding.epoch == epoch)
            })
        };
        {
            let catalog = state.custom_agent_commands.lock().await;
            if !current_catalog_epoch(&catalog) {
                continue;
            }
        }
        let existing_source = state
            .history_sources
            .lock()
            .await
            .get(&key)
            .cloned()
            .filter(|source| {
                !source
                    .history_refresh
                    .retired
                    .load(std::sync::atomic::Ordering::Acquire)
            });
        let pooled_agent = if existing_source.is_none() {
            let agents = state.agents.lock().await;
            agents
                .get(&key)
                .filter(|cell| !agent_cell_is_retired(state, cell))
                .and_then(|cell| cell.get().cloned())
        } else {
            None
        };
        if let Some(agent) = pooled_agent {
            let catalog = state.custom_agent_commands.lock().await;
            if !current_catalog_epoch(&catalog) {
                continue;
            }
            if agent
                .cached_init_resp
                .agent_capabilities
                .session_capabilities
                .list
                .is_none()
            {
                state
                    .history_discovery_errors
                    .lock()
                    .await
                    .remove(&agent.cmd_key);
                state
                    .history_discovery_retries
                    .lock()
                    .await
                    .remove(&agent.cmd_key);
                tracing::debug!(target: "master_history", agent_id, "agent does not support session/list");
                continue;
            }
            drop(catalog);
            let gen_before = agent
                .history_refresh
                .generation
                .load(std::sync::atomic::Ordering::Acquire);
            let refreshed = refresh_agent_history(state, &agent).await;
            let catalog = state.custom_agent_commands.lock().await;
            if !current_catalog_epoch(&catalog) {
                continue;
            }
            drop(catalog);
            if refreshed.is_some()
                && agent
                    .history_refresh
                    .generation
                    .load(std::sync::atomic::Ordering::Acquire)
                    == gen_before
            {
                request_agent_history_refresh(state, &agent);
            } else if refreshed.is_none() {
                let failure = agent
                    .history_refresh
                    .failure
                    .lock()
                    .await
                    .unwrap_or(HistoryRefreshFailure::Other);
                state
                    .history_discovery_errors
                    .lock()
                    .await
                    .insert(agent.cmd_key.clone(), failure);
                tracing::warn!(target: "master_history", agent_id, "could not load agent history");
                all_succeeded = false;
            }
            continue;
        }

        let source = match existing_source {
            Some(source) => source,
            None => {
                ensure_history_source(
                    state,
                    &key,
                    agent_id,
                    &command,
                    &crate::agent_source::AgentSource::Host,
                )
                .await
            }
        };
        if !source
            .history_refresh
            .supports_list
            .load(std::sync::atomic::Ordering::Acquire)
        {
            state.history_discovery_errors.lock().await.remove(&key);
            state.history_discovery_retries.lock().await.remove(&key);
            continue;
        }
        let gen_before = source
            .history_refresh
            .generation
            .load(std::sync::atomic::Ordering::Acquire);
        let state_bg = Arc::clone(state);
        let source_bg = Arc::clone(&source);
        let mut refresh_task = tokio::spawn(async move {
            let subject = source_bg.history_subject();
            refresh_history_subject(&state_bg, &subject).await
        });
        match tokio::time::timeout(SERIAL_DISCOVERY_STEP_BUDGET, &mut refresh_task).await {
            Ok(Ok(refreshed)) => {
                if !finalize_host_source_discovery_step(
                    state,
                    &source,
                    &key,
                    agent_id,
                    catalog_epoch,
                    gen_before,
                    refreshed,
                )
                .await
                {
                    all_succeeded = false;
                }
            }
            Ok(Err(join_error)) => {
                tracing::warn!(
                    target: "master_history",
                    agent_id,
                    %join_error,
                    "history discovery task failed"
                );
                all_succeeded = false;
            }
            Err(_) => {
                let mut should_record_timeout = true;
                let mut timed_out_during_work = true;
                if let Ok(_refresh) = source.history_refresh.gate.try_lock() {
                    let catalog = state.custom_agent_commands.lock().await;
                    if !source_is_still_current(&catalog, &source, agent_id, catalog_epoch) {
                        should_record_timeout = false;
                        timed_out_during_work = false;
                    } else {
                        let completed_generation = source
                            .history_refresh
                            .generation
                            .load(std::sync::atomic::Ordering::Acquire)
                            != gen_before;
                        let supports_list = source
                            .history_refresh
                            .supports_list
                            .load(std::sync::atomic::Ordering::Acquire);
                        if !supports_list {
                            should_record_timeout = false;
                            timed_out_during_work = false;
                            state.history_discovery_errors.lock().await.remove(&key);
                            state.history_discovery_retries.lock().await.remove(&key);
                        } else if completed_generation {
                            should_record_timeout = false;
                            let failure = *source.history_refresh.failure.lock().await;
                            if let Some(failure) = failure {
                                state
                                    .history_discovery_errors
                                    .lock()
                                    .await
                                    .insert(key.clone(), failure);
                            } else {
                                timed_out_during_work = false;
                            }
                        }
                    }
                }
                if should_record_timeout {
                    let catalog = state.custom_agent_commands.lock().await;
                    if source_is_still_current(&catalog, &source, agent_id, catalog_epoch) {
                        let mut discovery_errors = state.history_discovery_errors.lock().await;
                        let mut failure_guard = source.history_refresh.failure.lock().await;
                        if failure_guard.is_none() {
                            *failure_guard = Some(HistoryRefreshFailure::Timeout);
                        }
                        let failure = failure_guard.unwrap_or(HistoryRefreshFailure::Timeout);
                        discovery_errors.insert(key.clone(), failure);
                    } else {
                        timed_out_during_work = false;
                    }
                }
                if timed_out_during_work {
                    all_succeeded = false;
                }
                state
                    .history_discovery_pending_steps
                    .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
                let state_cont = Arc::clone(state);
                let source_cont = Arc::clone(&source);
                let key_cont = key.clone();
                let agent_id_cont = agent_id.to_string();
                tokio::spawn(async move {
                    struct PendingDiscoveryStepGuard(Arc<MasterStateInner>);
                    impl Drop for PendingDiscoveryStepGuard {
                        fn drop(&mut self) {
                            self.0
                                .history_discovery_pending_steps
                                .fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
                        }
                    }
                    let _pending_guard = PendingDiscoveryStepGuard(Arc::clone(&state_cont));
                    if let Ok(refreshed) = refresh_task.await {
                        let _ = finalize_host_source_discovery_step(
                            &state_cont,
                            &source_cont,
                            &key_cont,
                            &agent_id_cont,
                            catalog_epoch,
                            gen_before,
                            refreshed,
                        )
                        .await;
                    }
                    drop(_pending_guard);
                    let publish = state_cont
                        .history_discovery_state
                        .load(std::sync::atomic::Ordering::Acquire)
                        == 0
                        && state_cont
                            .history_discovery_pending_steps
                            .load(std::sync::atomic::Ordering::Acquire)
                            == 0
                        && publish_history_sync_status(&state_cont).await;
                    if publish {
                        broadcast_ext_to_helpers(
                            &state_cont,
                            crate::session_registry::build_sessions_changed_notification(),
                        )
                        .await;
                    }
                });
            }
        }
    }
    all_succeeded
}

const SERIAL_DISCOVERY_STEP_BUDGET: std::time::Duration = std::time::Duration::from_secs(6);

fn source_is_still_current(
    catalog: &CustomAcpCatalog,
    source: &HistorySource,
    agent_id: &str,
    catalog_epoch: Option<u64>,
) -> bool {
    !source
        .history_refresh
        .retired
        .load(std::sync::atomic::Ordering::Acquire)
        && catalog_epoch.is_none_or(|epoch| {
            catalog
                .bindings
                .get(agent_id)
                .is_some_and(|binding| binding.epoch == epoch)
        })
}

async fn finalize_host_source_discovery_step(
    state: &Arc<MasterStateInner>,
    source: &Arc<HistorySource>,
    key: &str,
    agent_id: &str,
    catalog_epoch: Option<u64>,
    gen_before: u64,
    refreshed: Option<usize>,
) -> bool {
    let subject = source.history_subject();
    {
        let snapshot = state.registry.snapshot().await;
        let prompted = state.prompted_agent_pane_sessions.lock().await.clone();
        if !subject_needs_active_polling(state, &subject, &snapshot, &prompted).await {
            let mut refresh = source.history_refresh.gate.lock().await;
            if refresh.query.has_real_child() {
                if let Err(error) = refresh.query.stop_idle_process().await {
                    tracing::warn!(target: "master_history", %error, "cold-start history process cleanup failed");
                }
            }
        }
    }
    {
        let catalog = state.custom_agent_commands.lock().await;
        if !source_is_still_current(&catalog, source, agent_id, catalog_epoch) {
            return true;
        }
        if !source
            .history_refresh
            .supports_list
            .load(std::sync::atomic::Ordering::Acquire)
        {
            state.history_discovery_errors.lock().await.remove(key);
            state.history_discovery_retries.lock().await.remove(key);
            tracing::debug!(target: "master_history", agent_id, "agent does not support session/list");
            return true;
        }
        if refreshed.is_some()
            && source
                .history_refresh
                .generation
                .load(std::sync::atomic::Ordering::Acquire)
                == gen_before
        {
            request_history_source_refresh(state, source);
            return true;
        }
    }
    if refreshed.is_none() {
        let refresh = source.history_refresh.gate.lock().await;
        let catalog = state.custom_agent_commands.lock().await;
        if !source_is_still_current(&catalog, source, agent_id, catalog_epoch) {
            return true;
        }
        let should_run_worker = refresh.query.in_flight() || !refresh.query.recovery_paused();
        let mut discovery_errors = state.history_discovery_errors.lock().await;
        let failure = source
            .history_refresh
            .failure
            .lock()
            .await
            .unwrap_or(HistoryRefreshFailure::Other);
        discovery_errors.insert(source.cmd_key.clone(), failure);
        drop(discovery_errors);
        drop(catalog);
        drop(refresh);
        if should_run_worker {
            start_history_source_worker(state, source);
        }
        tracing::warn!(target: "master_history", agent_id, "could not load agent history");
        false
    } else {
        if refreshed.is_some() {
            let refresh = source.history_refresh.gate.lock().await;
            let catalog = state.custom_agent_commands.lock().await;
            if !source_is_still_current(&catalog, source, agent_id, catalog_epoch) {
                return true;
            }
            if refresh.last_count.is_some() && !refresh.query.in_flight() {
                let mut discovery_errors = state.history_discovery_errors.lock().await;
                let mut failure_guard = source.history_refresh.failure.lock().await;
                if *failure_guard == Some(HistoryRefreshFailure::Timeout) {
                    *failure_guard = None;
                    discovery_errors.remove(&source.cmd_key);
                } else if discovery_errors.get(&source.cmd_key)
                    == Some(&HistoryRefreshFailure::Timeout)
                {
                    discovery_errors.remove(&source.cmd_key);
                }
            }
        }
        true
    }
}

async fn host_history_agent_command(state: &MasterStateInner, agent_id: &str) -> String {
    state
        .custom_agent_commands
        .lock()
        .await
        .bindings
        .get(agent_id)
        .map(|binding| binding.command.clone())
        .unwrap_or_else(|| crate::agent_registry::build_acp_command(agent_id, None))
}

async fn wake_history_for_active_native_panes(state: &Arc<MasterStateInner>) {
    let sources: Vec<_> = state
        .history_sources
        .lock()
        .await
        .values()
        .filter(|source| {
            !source
                .history_refresh
                .retired
                .load(std::sync::atomic::Ordering::Acquire)
        })
        .cloned()
        .collect();
    let mut covered_keys = HashSet::new();
    for source in sources {
        covered_keys.insert(source.cmd_key.clone());
        if state
            .registry
            .has_active_unbound_native_pane(
                &source.resolved_agent_id,
                &source.source.session_location(),
            )
            .await
        {
            request_history_source_refresh(state, &source);
        }
    }
    let agents: Vec<_> = state
        .agents
        .lock()
        .await
        .values()
        .filter(|cell| !agent_cell_is_retired(state, cell))
        .filter_map(|cell| cell.get().cloned())
        .collect();
    for agent in agents {
        if covered_keys.contains(&agent.cmd_key) {
            continue;
        }
        if state
            .registry
            .has_active_unbound_native_pane(
                &agent.resolved_agent_id,
                &agent.source.session_location(),
            )
            .await
        {
            request_agent_history_refresh(state, &agent);
        }
    }
}

fn request_host_history_refresh(state: &Arc<MasterStateInner>) {
    request_host_history_discovery(state);
}

async fn refresh_custom_agent_catalog(state: &MasterStateInner) -> bool {
    let Some(wt) = state.wt.as_ref() else {
        return false; // Offline explicit helper history does not require discovery authority.
    };
    let result = async {
        let commands = tokio::time::timeout(
            HISTORY_REFRESH_INTERVAL,
            wt.request("get_custom_acp_commands", serde_json::Value::Null),
        )
        .await
        .map_err(|_| anyhow::anyhow!("custom ACP catalog read timed out"))??;
        config::parse_custom_acp_agent_catalog(&commands)
    }
    .await;
    match result {
        Ok(commands) => {
            let mut catalog = state.custom_agent_commands.lock().await;
            if catalog.known && catalog.commands() == commands {
                state
                    .history_discovery_errors
                    .lock()
                    .await
                    .remove("custom-agent-catalog");
                return false;
            }
            let discovery_commands = commands;
            let mut commands = discovery_commands.clone();
            // Startup argv is independently trusted for history, never discovery.
            // A current catalog binding takes precedence over that selected command.
            if let Some(id) = state
                .default_agent_id
                .as_ref()
                .filter(|id| id.starts_with("custom:"))
            {
                if !state.default_agent_cmd.trim().is_empty() {
                    commands
                        .entry(id.to_ascii_lowercase())
                        .or_insert_with(|| state.default_agent_cmd.clone());
                }
            }
            let mut removed: HashSet<_> = catalog
                .bindings
                .keys()
                .chain(catalog.inventories.keys())
                .filter(|id| !commands.contains_key(*id))
                .cloned()
                .collect();
            if !catalog.known {
                for row in state.registry.snapshot().await {
                    if let Some(key) = row.history_row_key().filter(|key| {
                        key.provider_id.starts_with("custom:")
                            && key.location == crate::agent_sessions::SessionLocation::Host
                            && key.session_universe.is_none()
                            && !commands.contains_key(&key.provider_id)
                    }) {
                        removed.insert(key.provider_id.clone());
                    }
                }
                for id in commands.keys().chain(removed.iter()) {
                    state
                        .registry
                        .invalidate_native_listing(
                            id,
                            &crate::agent_sessions::SessionLocation::Host,
                        )
                        .await;
                }
            }
            let changed: Vec<_> = catalog
                .bindings
                .iter()
                .filter(|(id, binding)| commands.get(*id) != Some(&binding.command))
                .map(|(id, binding)| (id.clone(), binding.epoch))
                .collect();
            let obsolete_keys: HashSet<_> = changed
                .iter()
                .filter_map(|(id, _)| {
                    catalog.bindings.get(id).map(|binding| {
                        agent_cmd_key(
                            &binding.command,
                            Some(id),
                            &crate::agent_source::AgentSource::Host,
                        )
                    })
                })
                .collect();
            catalog.unknown_cancelled.cancel();
            for (id, _) in &changed {
                if let Some(binding) = catalog.bindings.remove(id) {
                    binding.cancelled.cancel();
                }
                state
                    .registry
                    .invalidate_native_listing(id, &crate::agent_sessions::SessionLocation::Host)
                    .await;
            }
            for (id, command) in commands {
                if !catalog.bindings.contains_key(&id) {
                    state
                        .registry
                        .invalidate_native_listing(
                            &id,
                            &crate::agent_sessions::SessionLocation::Host,
                        )
                        .await;
                    catalog.epoch += 1;
                    let epoch = catalog.epoch;
                    catalog.bindings.insert(
                        id,
                        CustomAcpBinding {
                            command,
                            epoch,
                            cancelled: tokio_util::sync::CancellationToken::new(),
                            needs_complete_inventory: true,
                        },
                    );
                }
            }
            catalog.known = true;
            catalog.discovery_commands = discovery_commands;
            for id in removed {
                catalog.inventories.remove(&id);
                for row in state.registry.snapshot().await {
                    if row.history_row_key().is_some_and(|key| {
                        key.provider_id == id
                            && key.location == crate::agent_sessions::SessionLocation::Host
                            && key.session_universe.is_none()
                    }) {
                        let identity = crate::session_registry::SessionIdentity::from_info(&row);
                        state
                            .registry
                            .remove_identity_if(&identity, &|current| {
                                current.origin
                                    != Some(crate::agent_sessions::SessionOrigin::AgentPane)
                                    && matches!(
                                        current.status,
                                        Some(
                                            crate::agent_sessions::AgentStatus::Historical
                                                | crate::agent_sessions::AgentStatus::Ended
                                        )
                                    )
                            })
                            .await;
                    }
                }
            }
            let obsolete_epochs: HashSet<_> =
                changed.iter().map(|(_, epoch)| *epoch).chain([0]).collect();
            state
                .history_discovery_retries
                .lock()
                .await
                .retain(|key, _| !obsolete_keys.contains(key));
            state
                .history_discovery_errors
                .lock()
                .await
                .retain(|key, _| !obsolete_keys.contains(key));
            state
                .history_discovery_errors
                .lock()
                .await
                .remove("custom-agent-catalog");
            drop(catalog);
            let sources: Vec<_> = state
                .history_sources
                .lock()
                .await
                .values()
                .filter(|source| {
                    uses_custom_acp_catalog_for(&source.resolved_agent_id, &source.source)
                })
                .cloned()
                .collect();
            for source in sources {
                let obsolete_epochs = obsolete_epochs.clone();
                tokio::spawn(async move {
                    let mut refresh = source.history_refresh.gate.lock().await;
                    if refresh
                        .catalog_epoch
                        .is_some_and(|epoch| obsolete_epochs.contains(&epoch))
                    {
                        if let Err(error) = refresh.query.stop().await {
                            tracing::warn!(target: "master_history", %error, "obsolete custom ACP history query cleanup failed");
                        }
                        refresh.cwd_baseline = None;
                        refresh.next_refresh_at = None;
                        drop(refresh);
                        source.history_refresh.retry_requested.notify_one();
                    }
                });
            }
            let agents: Vec<_> = state
                .agents
                .lock()
                .await
                .values()
                .filter_map(|cell| cell.get().cloned())
                .collect();
            for agent in agents
                .into_iter()
                .filter(|agent| uses_custom_acp_catalog(agent))
            {
                let gate = Arc::clone(&agent.history_refresh.gate);
                let obsolete_epochs = obsolete_epochs.clone();
                tokio::spawn(async move {
                    let mut refresh = gate.lock().await;
                    if refresh
                        .catalog_epoch
                        .is_some_and(|epoch| obsolete_epochs.contains(&epoch))
                    {
                        if let Err(error) = refresh.query.stop().await {
                            tracing::warn!(target: "master_history", %error, "obsolete custom ACP history query cleanup failed");
                        }
                        refresh.cwd_baseline = None;
                        refresh.next_refresh_at = None;
                        drop(refresh);
                        agent.history_refresh.retry_requested.notify_one();
                    }
                });
            }
            true
        }
        Err(_) => {
            state
                .history_discovery_errors
                .lock()
                .await
                .insert("custom-agent-catalog".into(), HistoryRefreshFailure::Other);
            tracing::warn!(
                target: "master_history",
                "custom ACP catalog read failed; retaining last trusted catalog"
            );
            false
        }
    }
}

async fn retry_failed_host_history_discovery(state: &Arc<MasterStateInner>) {
    use std::sync::atomic::Ordering;
    let stopped: Vec<_> = state
        .history_discovery_retries
        .lock()
        .await
        .iter()
        .filter(|(_, retry)| retry.startup_exhausted)
        .map(|(key, _)| key.clone())
        .collect();
    for key in stopped {
        let epoch = state.startup_registry.current_retry_epoch(&key);
        let mut reopened = false;
        if let Some(retry) = state.history_discovery_retries.lock().await.get_mut(&key) {
            let before = retry.retry_epoch;
            retry.observe_retry_epoch(epoch);
            reopened = retry.retry_epoch > before;
        }
        if reopened {
            let source = state.history_sources.lock().await.get(&key).cloned();
            if let Some(source) = source {
                source
                    .history_refresh
                    .supports_list
                    .store(true, Ordering::Release);
                source
                    .history_refresh
                    .gate
                    .lock()
                    .await
                    .retry_paused_history();
            }
        }
    }
    if state.history_discovery_state.load(Ordering::Acquire) == 0 {
        let due_keys: Vec<_> = state
            .history_discovery_retries
            .lock()
            .await
            .iter()
            .filter(|(_, retry)| retry.retry_due())
            .map(|(key, _)| key.clone())
            .collect();
        if !due_keys.is_empty() {
            let sources = state.history_sources.lock().await;
            let has_idle_due = due_keys.into_iter().any(|key| {
                sources.get(&key).is_none_or(|source| {
                    source
                        .history_refresh
                        .gate
                        .try_lock()
                        .is_ok_and(|refresh| !refresh.query.in_flight())
                })
            });
            drop(sources);
            if has_idle_due {
                start_host_history_discovery_worker(state);
            }
        }
    }
}

async fn take_ineligible_host_history_sources(
    state: &MasterStateInner,
    eligible_keys: &HashSet<AgentCmdKey>,
    catalog: &CustomAcpCatalog,
) -> Vec<Arc<HistorySource>> {
    let pooled_keys: HashSet<AgentCmdKey> = {
        let agents = state.agents.lock().await;
        agents
            .iter()
            .filter(|(_, cell)| !agent_cell_is_retired(state, cell))
            .filter_map(|(key, cell)| cell.get().map(|_| key.clone()))
            .collect()
    };
    let mut sources = state.history_sources.lock().await;
    let remove_keys: Vec<_> = sources
        .iter()
        .filter(|(key, source)| {
            source.source == crate::agent_source::AgentSource::Host
                && !eligible_keys.contains(*key)
                && !pooled_keys.contains(*key)
                && !matches!(
                    source.resolved_agent_id.as_str(),
                    crate::agent_registry::GEMINI_AGENT_ID
                        | crate::agent_registry::ANTIGRAVITY_AGENT_ID
                )
                && catalog
                    .permit_for(
                        &source.resolved_agent_id,
                        &source.source,
                        key,
                        &source.history_refresh,
                        state,
                    )
                    .is_none()
        })
        .map(|(key, _)| key.clone())
        .collect();
    remove_keys
        .into_iter()
        .filter_map(|key| sources.remove(&key))
        .collect()
}

/// Retire removed sources AFTER releasing any `custom_agent_commands` guard so
/// `sync_host_history_subject`'s `mutation_gate -> custom_agent_commands` lock order
/// can never invert with retirement (`custom_agent_commands -> mutation_gate`).
async fn retire_removed_host_history_sources(ineligible: Vec<Arc<HistorySource>>) {
    // Keep `history_queries` entries across retirement so any unconfirmed
    // `stop()` quarantine stays bound to the key if the provider returns.
    for source in ineligible {
        *source.history_refresh.failure.lock().await = None;
        if mark_history_refresh_retired(&source.history_refresh).await {
            tokio::spawn(async move {
                retire_history_refresh_after_mark(&source.history_refresh, source.source_id).await;
            });
        }
    }
}

async fn select_host_history_discovery_targets(
    state: &MasterStateInner,
    agent_ids: Vec<&str>,
    custom_commands: &HashMap<String, String>,
    full_discovery: bool,
) -> Vec<String> {
    if full_discovery {
        return agent_ids.into_iter().map(str::to_string).collect();
    }
    let due_keys: HashSet<AgentCmdKey> = state
        .history_discovery_retries
        .lock()
        .await
        .iter()
        .filter(|(_, retry)| retry.retry_due())
        .map(|(key, _)| key.clone())
        .collect();
    if due_keys.is_empty() {
        return Vec::new();
    }
    let sources = state.history_sources.lock().await;
    let mut selected = Vec::new();
    for id in agent_ids {
        let key = agent_cmd_key(
            &custom_commands
                .get(id)
                .cloned()
                .unwrap_or_else(|| crate::agent_registry::build_acp_command(id, None)),
            Some(id),
            &crate::agent_source::AgentSource::Host,
        );
        if due_keys.contains(&key)
            && sources.get(&key).is_none_or(|source| {
                source
                    .history_refresh
                    .gate
                    .try_lock()
                    .is_ok_and(|refresh| !refresh.query.in_flight())
            })
        {
            selected.push(id.to_string());
        }
    }
    selected
}

fn request_host_history_discovery(state: &Arc<MasterStateInner>) {
    state
        .history_discovery_full_requested
        .store(true, std::sync::atomic::Ordering::Release);
    start_host_history_discovery_worker(state);
}

fn start_host_history_discovery_worker(state: &Arc<MasterStateInner>) {
    use std::sync::atomic::Ordering;
    // Bit 0 owns the single worker; bit 1 requests another pass. Every
    // trigger honors startup-failure backoff. The worker's idle transition
    // is atomic with respect to requests, even on COM threads.
    if state.history_discovery_state.fetch_or(3, Ordering::AcqRel) & 1 != 0 {
        return;
    }
    let guard = Arc::clone(&state.history_refresh).try_lock_owned().ok();
    let state = Arc::clone(state);
    tokio::task::spawn_local(async move {
        // Survives the short-lived control client; overlapping windows share one refresh.
        let _guard = match guard {
            Some(guard) => guard,
            None => Arc::clone(&state.history_refresh).lock_owned().await,
        };
        loop {
            state
                .history_discovery_state
                .fetch_and(!2, Ordering::AcqRel);
            let full_discovery = state
                .history_discovery_full_requested
                .swap(false, Ordering::AcqRel);
            if full_discovery {
                state
                    .history_discovery_errors
                    .lock()
                    .await
                    .retain(|key, _| key == "custom-agent-catalog");
            }
            let allowed_ids = state.allowed_agent_ids.clone();
            let discovery = tokio::task::spawn_blocking(move || {
                let npx_available = crate::agent_check::host_npx_available();
                host_history_agent_ids(allowed_ids.as_ref(), |agent_id| {
                    let status =
                        crate::agent_check::check_host_agent_availability(agent_id, npx_available);
                    status.launch_ready
                })
            })
            .await;
            match discovery {
                Ok(agent_ids) => {
                    let catalog = state.custom_agent_commands.lock().await;
                    let custom_commands = catalog.commands();
                    let agent_ids: Vec<&str> = agent_ids
                        .into_iter()
                        .chain(custom_commands.keys().map(String::as_str))
                        .collect();
                    let mut eligible_keys = HashSet::new();
                    for id in &agent_ids {
                        eligible_keys.insert(agent_cmd_key(
                            &custom_commands.get(*id).cloned().unwrap_or_else(|| {
                                crate::agent_registry::build_acp_command(id, None)
                            }),
                            Some(id),
                            &crate::agent_source::AgentSource::Host,
                        ));
                    }
                    state
                        .history_discovery_retries
                        .lock()
                        .await
                        .retain(|key, _| eligible_keys.contains(key));
                    let ineligible =
                        take_ineligible_host_history_sources(&state, &eligible_keys, &catalog)
                            .await;
                    state
                        .history_discovery_errors
                        .lock()
                        .await
                        .retain(|key, _| {
                            key == "custom-agent-catalog" || eligible_keys.contains(key)
                        });
                    let target_ids = select_host_history_discovery_targets(
                        &state,
                        agent_ids,
                        &custom_commands,
                        full_discovery,
                    )
                    .await;
                    drop(catalog);
                    retire_removed_host_history_sources(ineligible).await;
                    if !target_ids.is_empty() {
                        let target_refs: Vec<&str> =
                            target_ids.iter().map(String::as_str).collect();
                        refresh_host_history_agents(&state, &target_refs).await;
                    }
                }
                Err(error) => {
                    state
                        .history_discovery_errors
                        .lock()
                        .await
                        .insert("host-discovery".into(), HistoryRefreshFailure::Other);
                    tracing::error!(target: "master_history", %error, "host agent availability check failed");
                }
            }
            // Keep the last completed outcome during subsequent refreshes. Resetting
            // to Loading on every snapshot request would prevent an empty list settling.
            if publish_history_sync_status(&state).await {
                broadcast_ext_to_helpers(
                    &state,
                    crate::session_registry::build_sessions_changed_notification(),
                )
                .await;
            }
            if state
                .history_discovery_state
                .compare_exchange(1, 0, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                // A slow step or pooled refresh can finish while discovery awaits
                // subscribers or transitions `1 -> 0`. Reconcile after releasing
                // worker ownership so a suppressed `Loading -> Ready` never drops.
                if state
                    .history_discovery_pending_steps
                    .load(Ordering::Acquire)
                    == 0
                    && publish_history_sync_status(&state).await
                {
                    broadcast_ext_to_helpers(
                        &state,
                        crate::session_registry::build_sessions_changed_notification(),
                    )
                    .await;
                }
                break;
            }
        }
    });
}

fn request_history_retry(state: &Arc<MasterStateInner>, agent: Option<Arc<AgentCli>>) {
    use std::sync::atomic::Ordering;

    let state = Arc::clone(state);
    tokio::task::spawn_local(async move {
        let discover = agent.is_none();
        let retained: Vec<_> = if discover {
            state
                .history_queries
                .lock()
                .await
                .values()
                .cloned()
                .collect()
        } else {
            Vec::new()
        };
        let agents = match agent.as_ref() {
            Some(agent) => vec![Arc::clone(agent)],
            None => state
                .agents
                .lock()
                .await
                .values()
                .filter_map(|cell| cell.get().cloned())
                .collect(),
        };
        let sources = if discover {
            state
                .history_sources
                .lock()
                .await
                .values()
                .cloned()
                .collect()
        } else {
            Vec::new()
        };
        let mut gates = Vec::new();
        for gate in retained
            .into_iter()
            .chain(
                sources
                    .iter()
                    .map(|source| Arc::clone(&source.history_refresh.gate)),
            )
            .chain(
                agents
                    .iter()
                    .map(|agent| Arc::clone(&agent.history_refresh.gate)),
            )
        {
            if !gates.iter().any(|known| Arc::ptr_eq(known, &gate)) {
                gates.push(gate);
            }
        }
        for gate in gates {
            let state = Arc::clone(&state);
            let bound = agent.clone();
            tokio::task::spawn_local(async move {
                let ineligible_wsl_keys: HashSet<AgentCmdKey> = if bound.is_none() {
                    let sources: Vec<_> = state
                        .history_sources
                        .lock()
                        .await
                        .values()
                        .filter(|source| {
                            !source.history_refresh.retired.load(Ordering::Acquire)
                                && Arc::ptr_eq(&source.history_refresh.gate, &gate)
                                && matches!(
                                    source.source,
                                    crate::agent_source::AgentSource::Wsl { .. }
                                )
                        })
                        .cloned()
                        .collect();
                    if sources.is_empty() {
                        HashSet::new()
                    } else {
                        let eligible = resolve_wsl_refresh_eligibility(&state, &sources).await;
                        sources
                            .into_iter()
                            .filter(|source| !eligible.contains(&source.cmd_key))
                            .map(|source| source.cmd_key.clone())
                            .collect()
                    }
                } else {
                    HashSet::new()
                };
                if bound.is_none() && !ineligible_wsl_keys.is_empty() {
                    return;
                }
                let mut refresh = gate.lock().await;
                if bound
                    .as_ref()
                    .is_some_and(|agent| agent.history_refresh.retired.load(Ordering::Acquire))
                {
                    return;
                }
                let reopened = refresh.retry_paused_history();
                drop(refresh);
                let matching_sources: Vec<Arc<HistorySource>> = match bound.as_ref() {
                    Some(agent) => state
                        .history_sources
                        .lock()
                        .await
                        .get(&agent.cmd_key)
                        .cloned()
                        .into_iter()
                        .collect(),
                    None => state
                        .history_sources
                        .lock()
                        .await
                        .values()
                        .filter(|source| Arc::ptr_eq(&source.history_refresh.gate, &gate))
                        .cloned()
                        .collect(),
                };
                let mut source_keys = HashSet::new();
                for source in matching_sources {
                    if source.history_refresh.retired.load(Ordering::Acquire) {
                        continue;
                    }
                    source
                        .history_refresh
                        .supports_list
                        .store(true, Ordering::Release);
                    source_keys.insert(source.cmd_key.clone());
                    if reopened {
                        tracing::info!(target: "master_history",
                            agent_id = %source.resolved_agent_id, agent_source = %source.source,
                            "explicit history retry reopened automatic recovery");
                        source.history_refresh.retry_requested.notify_one();
                    }
                    request_history_source_refresh(&state, &source);
                }
                let agents = match bound {
                    Some(agent) => vec![agent],
                    None => state
                        .agents
                        .lock()
                        .await
                        .values()
                        .filter_map(|cell| cell.get())
                        .filter(|agent| Arc::ptr_eq(&agent.history_refresh.gate, &gate))
                        .cloned()
                        .collect(),
                };
                for agent in agents {
                    if source_keys.contains(&agent.cmd_key)
                        || agent.history_refresh.retired.load(Ordering::Acquire)
                    {
                        continue;
                    }
                    if reopened {
                        tracing::info!(target: "master_history",
                            agent_id = %agent.resolved_agent_id, agent_source = %agent.source,
                            "explicit history retry reopened automatic recovery");
                        agent.history_refresh.retry_requested.notify_one();
                    }
                    request_agent_history_refresh(&state, &agent);
                }
            });
        }
        if discover {
            request_host_history_refresh(&state);
        }
    });
}

/// Ordinary reads never contact agents. Only an explicit rescan may refresh.
async fn handle_sessions_list(
    state: &std::sync::Arc<MasterStateInner>,
    agent: Option<&Arc<AgentCli>>,
    parsed: &crate::session_registry::SessionsListParams,
) -> acp::Result<acp::schema::v1::ExtResponse> {
    handle_sessions_list_with_probe(state, agent, parsed, |mut sessions| async move {
        crate::session_watcher::copilot_status::enrich_snapshot(&mut sessions).await;
        sessions
    })
    .await
}

async fn resolve_wsl_refresh_eligibility(
    state: &Arc<MasterStateInner>,
    wsl_sources: &[Arc<HistorySource>],
) -> HashSet<AgentCmdKey> {
    use crate::agent_sessions::{AgentStatus, SessionLocation};
    let live_distros: Vec<String> = {
        let agents = state.agents.lock().await;
        agents
            .values()
            .filter(|cell| !agent_cell_is_retired(state, cell))
            .filter_map(|cell| cell.get())
            .filter_map(|agent| agent.source.distro().map(str::to_string))
            .collect()
    };
    let active_distros: Vec<String> = state
        .registry
        .snapshot()
        .await
        .into_iter()
        .filter(|row| {
            matches!(
                row.status,
                Some(AgentStatus::Working | AgentStatus::Idle | AgentStatus::Attention)
            )
        })
        .filter_map(|row| match row.location {
            SessionLocation::Wsl { distro } => Some(distro),
            _ => None,
        })
        .collect();

    let mut eligible = HashSet::new();
    let mut idle_sources = Vec::new();
    for source in wsl_sources {
        let Some(distro) = source.source.distro() else {
            continue;
        };
        let has_live_agent = live_distros
            .iter()
            .any(|live| live.eq_ignore_ascii_case(distro));
        let has_active_session = active_distros
            .iter()
            .any(|active| active.eq_ignore_ascii_case(distro));
        let has_native_pane = state
            .registry
            .has_active_unbound_native_pane(
                &source.resolved_agent_id,
                &source.source.session_location(),
            )
            .await;
        if has_live_agent || has_active_session || has_native_pane {
            eligible.insert(source.cmd_key.clone());
        } else {
            idle_sources.push(Arc::clone(source));
        }
    }
    if idle_sources.is_empty() {
        return eligible;
    }

    #[cfg(test)]
    let snapshot = match state.wsl_distro_probe.lock().await.clone() {
        Some(snapshot) => snapshot,
        None => crate::agent_source::probe_wsl_distros().await,
    };
    #[cfg(not(test))]
    let snapshot = crate::agent_source::probe_wsl_distros().await;

    let mut unregistered = Vec::new();
    for source in idle_sources {
        let Some(distro) = source.source.distro() else {
            continue;
        };
        let is_registered = snapshot
            .registered
            .as_ref()
            .is_none_or(|list| list.iter().any(|name| name.eq_ignore_ascii_case(distro)));
        if !is_registered {
            unregistered.push(source);
            continue;
        }
        if snapshot
            .running
            .iter()
            .any(|running| running.eq_ignore_ascii_case(distro))
        {
            eligible.insert(source.cmd_key.clone());
        }
    }
    if !unregistered.is_empty() {
        let mut removed = Vec::with_capacity(unregistered.len());
        let mut errors = state.history_discovery_errors.lock().await;
        let mut retries = state.history_discovery_retries.lock().await;
        let mut sources = state.history_sources.lock().await;
        for source in unregistered {
            errors.remove(&source.cmd_key);
            retries.remove(&source.cmd_key);
            if sources
                .get(&source.cmd_key)
                .is_some_and(|current| Arc::ptr_eq(current, &source))
            {
                if let Some(removed_source) = sources.remove(&source.cmd_key) {
                    removed.push(removed_source);
                }
            } else {
                removed.push(source);
            }
        }
        drop(sources);
        drop(retries);
        drop(errors);
        retire_removed_host_history_sources(removed).await;
    }
    eligible
}

async fn request_non_discovery_history_refresh(state: &Arc<MasterStateInner>) {
    let sources: Vec<_> = state
        .history_sources
        .lock()
        .await
        .values()
        .filter(|source| {
            !source
                .history_refresh
                .retired
                .load(std::sync::atomic::Ordering::Acquire)
        })
        .cloned()
        .collect();
    let agents: Vec<_> = state
        .agents
        .lock()
        .await
        .values()
        .filter(|cell| !agent_cell_is_retired(state, cell))
        .filter_map(|cell| cell.get().cloned())
        .collect();
    let is_non_discovery = |agent_id: &str,
                            source: &crate::agent_source::AgentSource,
                            cmd_key: &str,
                            history_refresh: &AgentHistoryRefresh,
                            catalog: &CustomAcpCatalog| {
        *source != crate::agent_source::AgentSource::Host
            || matches!(
                agent_id,
                crate::agent_registry::GEMINI_AGENT_ID
                    | crate::agent_registry::ANTIGRAVITY_AGENT_ID
            )
            || (uses_custom_acp_catalog_for(agent_id, source)
                && !catalog
                    .discovery_commands
                    .contains_key(&agent_id.to_ascii_lowercase())
                && catalog
                    .permit_for(agent_id, source, cmd_key, history_refresh, state)
                    .is_some())
    };
    let (host_sources, wsl_sources, refresh_agents) = {
        let catalog = state.custom_agent_commands.lock().await;
        let mut covered_keys = HashSet::new();
        let mut host_sources = Vec::new();
        let mut wsl_sources = Vec::new();
        for source in sources {
            if !is_non_discovery(
                &source.resolved_agent_id,
                &source.source,
                &source.cmd_key,
                &source.history_refresh,
                &catalog,
            ) {
                continue;
            }
            covered_keys.insert(source.cmd_key.clone());
            match source.source {
                crate::agent_source::AgentSource::Host => host_sources.push(source),
                crate::agent_source::AgentSource::Wsl { .. } => wsl_sources.push(source),
            }
        }
        let refresh_agents: Vec<_> = agents
            .into_iter()
            .filter(|agent| {
                !covered_keys.contains(&agent.cmd_key)
                    && is_non_discovery(
                        &agent.resolved_agent_id,
                        &agent.source,
                        &agent.cmd_key,
                        &agent.history_refresh,
                        &catalog,
                    )
            })
            .collect();
        (host_sources, wsl_sources, refresh_agents)
    };
    for source in host_sources {
        request_history_source_refresh(state, &source);
    }
    for agent in refresh_agents {
        request_agent_history_refresh(state, &agent);
    }
    if !wsl_sources.is_empty() {
        let state = Arc::clone(state);
        tokio::spawn(async move {
            let eligible = resolve_wsl_refresh_eligibility(&state, &wsl_sources).await;
            for source in wsl_sources {
                if eligible.contains(&source.cmd_key) {
                    request_history_source_refresh(&state, &source);
                }
            }
        });
    }
}

async fn handle_sessions_list_with_probe<F, Fut>(
    state: &std::sync::Arc<MasterStateInner>,
    agent: Option<&Arc<AgentCli>>,
    parsed: &crate::session_registry::SessionsListParams,
    probe: F,
) -> acp::Result<acp::schema::v1::ExtResponse>
where
    F: FnOnce(Vec<crate::session_registry::SessionInfo>) -> Fut,
    Fut: std::future::Future<Output = Vec<crate::session_registry::SessionInfo>>,
{
    if parsed.retry_history && !parsed.rescan {
        return Err(acp::Error::invalid_params().data("history retry requires an explicit rescan"));
    }
    if parsed.rescan {
        if parsed.retry_history {
            request_history_retry(state, agent.cloned());
        } else if let Some(agent) = agent {
            // F5 shares the bound source's worker, but the helper's ACP
            // dispatch must never wait behind a slow history request.
            let shared_source = state
                .history_sources
                .lock()
                .await
                .get(&agent.cmd_key)
                .cloned()
                .filter(|source| {
                    !source
                        .history_refresh
                        .retired
                        .load(std::sync::atomic::Ordering::Acquire)
                });
            if let Some(source) = shared_source {
                request_history_source_refresh(state, &source);
            } else {
                request_agent_history_refresh(state, agent);
            }
        } else {
            request_host_history_refresh(state);
            request_non_discovery_history_refresh(state).await;
        }
    }

    // Read readiness first so a refresh cannot pair an old empty snapshot with
    // its newly published Ready status.
    let history_status = *state.history_status.borrow();
    let snapshot = state.registry.snapshot().await;
    let mut candidates: std::collections::HashMap<_, _> = snapshot
        .iter()
        .filter(|row| crate::session_watcher::copilot_status::eligible(row))
        .map(|row| {
            (
                crate::session_registry::SessionIdentity::from_info(row),
                row.clone(),
            )
        })
        .collect();
    let evidence: std::collections::HashMap<_, _> = probe(snapshot)
        .await
        .into_iter()
        .filter(|row| row.status == Some(crate::agent_sessions::AgentStatus::InUse))
        .filter_map(|row| {
            let identity = crate::session_registry::SessionIdentity::from_info(&row);
            candidates
                .remove(&identity)
                .map(|original| (identity, original))
        })
        .collect();
    // Reconcile before collecting panes: registrations made during the probe
    // need ownership queries too. Apply external evidence only to unchanged
    // historical rows, never resurrecting removed rows or overriding new bindings.
    let mut sessions = state.registry.effective_snapshot().await;
    for row in &mut sessions {
        let identity = crate::session_registry::SessionIdentity::from_info(row);
        if evidence.get(&identity) == Some(row) {
            row.status = Some(crate::agent_sessions::AgentStatus::InUse);
        }
        row.owner_window_id = None;
        row.background_tab = None;
    }

    // Enrich only the response copy; pane/window attribution is not registry state.
    if let Some(wt) = state.wt.as_ref() {
        use crate::agent_sessions::AgentStatus;
        use futures::{stream, StreamExt};
        let panes: std::collections::HashSet<uuid::Uuid> = sessions
            .iter()
            .filter(|row| {
                matches!(
                    row.status,
                    Some(
                        AgentStatus::Idle
                            | AgentStatus::Working
                            | AgentStatus::Attention
                            | AgentStatus::Error
                    )
                )
            })
            .filter_map(|row| row.pane_session_id.as_deref())
            .filter_map(|pane| uuid::Uuid::parse_str(pane).ok())
            .filter(|pane| !pane.is_nil())
            .collect();
        let mut requests = stream::iter(panes)
            .map(|pane| async move {
                let result = wt
                    .request(
                        "get_pane_context",
                        serde_json::json!({
                            "session_id": pane.to_string(), "max_lines": 0, "max_chars": 0
                        }),
                    )
                    .await;
                (pane, result)
            })
            .buffer_unordered(8);
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
        let mut owners = std::collections::HashMap::new();
        loop {
            match tokio::time::timeout_at(deadline, requests.next()).await {
                Ok(Some((pane, Ok(context)))) => {
                    if let Some(window_id) = pane_context_owner_window(pane, &context) {
                        owners.insert(
                            pane,
                            (window_id, pane_context_background_tab(pane, &context)),
                        );
                    } else {
                        tracing::warn!(target: "master_history", %pane, "pane ownership context invalid; retaining unattributed status");
                    }
                }
                Ok(Some((pane, Err(error)))) => {
                    tracing::debug!(target: "master_history", %pane, %error, "pane ownership unavailable; retaining unattributed status");
                }
                Ok(None) => break,
                Err(_) => {
                    tracing::warn!(target: "master_history", "pane ownership snapshot timed out; retaining unresolved statuses");
                    break;
                }
            }
        }
        for row in &mut sessions {
            if !matches!(
                row.status,
                Some(
                    AgentStatus::Idle
                        | AgentStatus::Working
                        | AgentStatus::Attention
                        | AgentStatus::Error
                )
            ) {
                continue;
            }
            if let Some((window_id, background_tab)) = row
                .pane_session_id
                .as_deref()
                .and_then(|pane| uuid::Uuid::parse_str(pane).ok())
                .and_then(|pane| owners.get(&pane).copied())
            {
                row.owner_window_id = Some(window_id);
                row.background_tab = background_tab;
            }
        }
    }

    sessions.sort_by(|l, r| l.session_id.0.cmp(&r.session_id.0));
    let hook_owners = state.hook_owned.lock().await.clone();
    let (pane_statuses, native_pane_observations) = state
        .registry
        .pane_status_snapshot_with_hook_owners(&hook_owners)
        .await;
    let raw = crate::session_registry::build_sessions_list_response(
        sessions,
        Some(history_status.status),
        history_status.error_kind,
        native_pane_observations,
        state.native_observation_receiver_generation,
        state.native_observation_receiver_generation.map(|_| {
            state
                .native_observation_listener_ready
                .load(std::sync::atomic::Ordering::Acquire)
        }),
        pane_statuses,
    );
    let mut response: serde_json::Value =
        serde_json::from_str(raw.get()).expect("serialized sessions response is valid JSON");
    response["program_badge_dispositions"] =
        serde_json::json!(state.registry.program_badge_dispositions().await);
    let raw = serde_json::value::to_raw_value(&response).expect("JSON value serializes");
    Ok(acp::schema::v1::ExtResponse::new(raw.into()))
}

fn pane_context_owner_window(pane: uuid::Uuid, context: &serde_json::Value) -> Option<u64> {
    let pane_context = context.get("pane")?.as_object()?;
    let returned_pane = uuid::Uuid::parse_str(pane_context.get("session_id")?.as_str()?).ok()?;
    if pane.is_nil() || returned_pane != pane {
        return None;
    }
    pane_context
        .get("window_id")?
        .as_u64()
        .filter(|window| *window != 0)
}

fn pane_context_background_tab(pane: uuid::Uuid, context: &serde_json::Value) -> Option<bool> {
    pane_context_owner_window(pane, context)?;
    context.get("pane")?.get("is_background_tab")?.as_bool()
}

#[cfg(test)]
mod history_background_tests {
    use super::pane_context_background_tab;

    #[test]
    fn membership_requires_bound_context_and_typed_boolean() {
        let pane = uuid::Uuid::new_v4();
        for expected in [true, false] {
            let context = serde_json::json!({
                "pane": { "session_id": pane.to_string(), "window_id": 42, "is_background_tab": expected }
            });
            assert_eq!(pane_context_background_tab(pane, &context), Some(expected));
        }
        for value in [
            serde_json::Value::Null,
            serde_json::json!("false"),
            serde_json::json!(0),
        ] {
            let context = serde_json::json!({
                "pane": { "session_id": pane.to_string(), "window_id": 42, "is_background_tab": value }
            });
            assert_eq!(pane_context_background_tab(pane, &context), None);
        }
        for context in [
            serde_json::json!({"pane": { "session_id": pane.to_string(), "window_id": 42 }}),
            serde_json::json!({"pane": { "session_id": uuid::Uuid::new_v4().to_string(), "window_id": 42, "is_background_tab": true }}),
            serde_json::json!({"pane": { "session_id": pane.to_string(), "window_id": 0, "is_background_tab": true }}),
            serde_json::json!({"is_background_tab": true}),
        ] {
            assert_eq!(pane_context_background_tab(pane, &context), None);
        }
    }
}

async fn handle_source_pane_session_by_pane(
    state: &std::sync::Arc<MasterStateInner>,
    parsed: &crate::session_registry::SourcePaneSessionByPaneParams,
) -> acp::Result<acp::schema::v1::ExtResponse> {
    let session_id = state
        .registry
        .lookup_active_by_pane(&parsed.pane_session_id)
        .await
        .map(|info| info.session_id);
    let raw = crate::session_registry::build_source_pane_session_by_pane_response(session_id);
    Ok(acp::schema::v1::ExtResponse::new(raw.into()))
}

struct SessionActivationReceipt {
    params: crate::session_registry::SessionActivateParams,
    response: crate::session_registry::SessionActivateResponse,
}

type SidebarResumeReservations =
    HashMap<crate::session_registry::SessionIdentity, SidebarResumeReservation>;

struct SidebarResumeReservation {
    token: uuid::Uuid,
    close: Option<SidebarResumeClose>,
}

struct SidebarResumeClose {
    acknowledged_content: Option<u64>,
    // COM events and stdout are independent; disposal can win the race.
    early_disposals: std::collections::VecDeque<u64>,
}

struct PendingSidebarResume<'a> {
    reservations: &'a std::sync::Mutex<SidebarResumeReservations>,
    identity: crate::session_registry::SessionIdentity,
    // A delayed completion must not release a newer activation's reservation.
    token: uuid::Uuid,
    dispatched: bool,
}

impl PendingSidebarResume<'_> {
    fn is_current(&self) -> bool {
        self.is_current_under_lock(
            &self
                .reservations
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        )
    }

    fn track_close(&self) {
        if let Some(entry) = self
            .reservations
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get_mut(&self.identity)
            .filter(|entry| entry.token == self.token)
        {
            entry.close = Some(SidebarResumeClose {
                acknowledged_content: None,
                early_disposals: Default::default(),
            });
        }
    }

    fn acknowledge_resume_content(&self, content: Option<u64>) {
        let content = content.filter(|id| *id != 0);
        let mut reservations = self
            .reservations
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(entry) = reservations
            .get_mut(&self.identity)
            .filter(|entry| entry.token == self.token)
        {
            let Some(close) = entry.close.as_mut() else {
                return;
            };
            if let Some(content) = content {
                if close.early_disposals.contains(&content) {
                    reservations.remove(&self.identity);
                } else {
                    close.early_disposals.clear();
                    close.acknowledged_content = Some(content);
                }
            } else {
                // Missing identity cannot be correlated or retried.
                entry.close = None;
            }
        }
    }

    fn release(&self) {
        let mut reservations = self
            .reservations
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if self.is_current_under_lock(&reservations) {
            reservations.remove(&self.identity);
        }
    }

    fn is_current_under_lock(&self, reservations: &SidebarResumeReservations) -> bool {
        reservations
            .get(&self.identity)
            .is_some_and(|entry| entry.token == self.token)
    }
}

impl Drop for PendingSidebarResume<'_> {
    fn drop(&mut self) {
        if !self.dispatched {
            self.release();
        }
    }
}

fn reserve_sidebar_resume<'a>(
    state: &'a MasterStateInner,
    parsed: &crate::session_registry::SessionActivateParams,
) -> Option<PendingSidebarResume<'a>> {
    let reservations = &state.pending_sidebar_resumes;
    let mut pending = reservations
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if pending.contains_key(&parsed.identity) {
        return None;
    }
    let token = uuid::Uuid::new_v4();
    pending.insert(
        parsed.identity.clone(),
        SidebarResumeReservation { token, close: None },
    );
    Some(PendingSidebarResume {
        reservations,
        identity: parsed.identity.clone(),
        token,
        dispatched: false,
    })
}

fn observe_sidebar_resume_disposal(state: &MasterStateInner, params: &serde_json::Value) {
    let Some(content_id) = params["resume_content_id"].as_u64().filter(|id| *id != 0) else {
        return;
    };
    state
        .pending_sidebar_resumes
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .retain(|_, entry| {
            let Some(close) = entry.close.as_mut() else {
                return true;
            };
            if let Some(acknowledged) = close.acknowledged_content {
                return acknowledged != content_id;
            }
            const EARLY_DISPOSAL_CAPACITY: usize = 16;
            if !close.early_disposals.contains(&content_id) {
                if close.early_disposals.len() == EARLY_DISPOSAL_CAPACITY {
                    close.early_disposals.pop_front();
                }
                close.early_disposals.push_back(content_id);
            }
            true
        });
}

fn valid_wsl_sidebar_resume_context(distro: &str, cwd: &std::path::Path) -> bool {
    !distro.trim().is_empty()
        && cwd
            .to_str()
            .is_some_and(|cwd| cwd.starts_with('/') && !cwd.contains('\0'))
}

async fn release_pending_sidebar_resume_for_binding(
    state: &MasterStateInner,
    session_id: &str,
    pane_session_id: &str,
) {
    let session_id = acp::schema::v1::SessionId::new(session_id);
    let identities = state
        .pending_sidebar_resumes
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .iter()
        .filter(|(identity, _)| identity.session_id == session_id)
        .map(|(identity, entry)| (identity.clone(), entry.token))
        .collect::<Vec<_>>();
    let pane_key = crate::agent_sessions::pane_key(pane_session_id);
    for (identity, token) in identities {
        if identity.history_key.as_ref().is_some_and(|key| {
            key.provider_id == crate::agent_registry::ANTIGRAVITY_AGENT_ID && key.location.is_wsl()
        }) && !state.hook_owned.lock().await.contains(&identity)
        {
            continue;
        }
        let binding_matches = state
            .registry
            .lookup_identity(&identity)
            .await
            .is_some_and(|row| {
                row.pane_session_id.as_deref().is_some_and(|registered| {
                    crate::agent_sessions::pane_key(registered) == pane_key
                })
            });
        if binding_matches {
            let mut reservations = state
                .pending_sidebar_resumes
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if reservations
                .get(&identity)
                .is_some_and(|entry| entry.token == token)
            {
                reservations.remove(&identity);
            }
        }
    }
}

fn encode_session_activation(
    response: &crate::session_registry::SessionActivateResponse,
) -> acp::schema::v1::ExtResponse {
    let raw = serde_json::value::to_raw_value(response)
        .expect("SessionActivateResponse serialization is infallible");
    acp::schema::v1::ExtResponse::new(raw.into())
}

fn read_session_activation_receipt(
    receipt: &SessionActivationReceipt,
    params: &crate::session_registry::SessionActivateParams,
) -> acp::Result<acp::schema::v1::ExtResponse> {
    if receipt.params != *params {
        return Err(acp::Error::invalid_params()
            .data("activation ID belongs to a different session or window"));
    }
    Ok(encode_session_activation(&receipt.response))
}

async fn handle_session_activation_status(
    state: &MasterStateInner,
    parsed: &crate::session_registry::SessionActivateParams,
) -> acp::Result<acp::schema::v1::ExtResponse> {
    let receipts = state.session_activation_receipts.lock().await;
    if let Some(receipt) = receipts.get(&parsed.activation_id) {
        return read_session_activation_receipt(receipt, parsed);
    }
    Ok(encode_session_activation(
        &crate::session_registry::SessionActivateResponse {
            activation_id: parsed.activation_id.clone(),
            state: crate::session_registry::SessionActivationState::Unknown,
            action: String::new(),
            accepted: false,
            launched: false,
            detail: None,
        },
    ))
}

async fn handle_session_activate(
    state: &Arc<MasterStateInner>,
    parsed: &crate::session_registry::SessionActivateParams,
) -> acp::Result<acp::schema::v1::ExtResponse> {
    use crate::session_registry::{SessionActivateResponse, SessionActivationState};

    let mut receipts = state.session_activation_receipts.lock().await;
    if let Some(receipt) = receipts.get(&parsed.activation_id) {
        return read_session_activation_receipt(receipt, parsed);
    }
    if parsed.window_id == 0 || parsed.activation_id.trim().is_empty() {
        return Err(acp::Error::invalid_params().data("activation target is incomplete"));
    }
    if receipts.len() >= 256 {
        // Never evict in-flight operations. A missing status receipt is unknown,
        // not permission for the client to dispatch the operation again.
        let completed = receipts
            .iter()
            .find(|(_, receipt)| receipt.response.state != SessionActivationState::Pending)
            .map(|(id, _)| id.clone());
        if let Some(id) = completed {
            receipts.remove(&id);
        } else {
            return Err(acp::Error::internal_error().data("too many pending session activations"));
        }
    }
    receipts.insert(
        parsed.activation_id.clone(),
        SessionActivationReceipt {
            params: parsed.clone(),
            response: SessionActivateResponse {
                activation_id: parsed.activation_id.clone(),
                state: SessionActivationState::Pending,
                action: String::new(),
                accepted: false,
                launched: false,
                detail: None,
            },
        },
    );
    drop(receipts);

    // The master owns completion even if the short-lived CLI disconnects.
    let state = state.clone();
    let parsed = parsed.clone();
    let (sender, receiver) = tokio::sync::oneshot::channel();
    tokio::task::spawn_local(async move {
        let response = execute_session_activation(&state, &parsed).await;
        state.session_activation_receipts.lock().await.insert(
            parsed.activation_id.clone(),
            SessionActivationReceipt {
                params: parsed,
                response: response.clone(),
            },
        );
        // A disconnected caller retrieves the receipt through the status method.
        let _ = sender.send(response);
    });
    let response = receiver.await.map_err(|error| {
        tracing::error!(%error, "session activation worker did not complete");
        acp::Error::internal_error().data("session activation outcome is unknown")
    })?;
    Ok(encode_session_activation(&response))
}

async fn execute_session_activation(
    state: &MasterStateInner,
    parsed: &crate::session_registry::SessionActivateParams,
) -> crate::session_registry::SessionActivateResponse {
    use crate::agent_sessions::{AgentStatus, SessionOrigin};
    use crate::session_mgmt::{
        decide_enter_action, liveness_from_status, EnterAction, RowSnapshot,
    };

    macro_rules! respond {
        ($action:expr, $accepted:expr, $detail:expr) => {
            respond!($action, $accepted, $detail, Complete)
        };
        ($action:expr, $accepted:expr, $detail:expr, $state:ident) => {{
            crate::session_registry::SessionActivateResponse {
                activation_id: parsed.activation_id.clone(),
                state: crate::session_registry::SessionActivationState::$state,
                action: $action.to_string(),
                accepted: $accepted,
                launched: false,
                detail: $detail,
            }
        }};
    }
    let failed = |action: &str, error: anyhow::Error| {
        let mut response = respond!(action, false, Some(error.to_string()));
        if crate::shell::wt_channel::request_outcome_unknown(&error) {
            response.state = crate::session_registry::SessionActivationState::Unknown;
        }
        response
    };
    let focus = |pane_session_id: String| async move {
        let Some(wt) = state.wt.as_ref() else {
            return respond!(
                "focus",
                false,
                Some("Terminal activation service is unavailable.".to_string())
            );
        };
        match wt
            .request(
                "focus_pane",
                serde_json::json!({ "session_id": pane_session_id }),
            )
            .await
        {
            Ok(_) => respond!("focus", true, None),
            Err(error) => failed("focus", error),
        }
    };

    let Some(mut row) = state.registry.lookup_identity(&parsed.identity).await else {
        return respond!(
            "not_found",
            false,
            Some("The selected session is no longer available.".to_string())
        );
    };
    let status = row.status.clone().unwrap_or(AgentStatus::Historical);
    let liveness = liveness_from_status(&status, row.pane_session_id.clone());
    // Focusing an existing live pane does not require a launchable provider.
    if let crate::session_mgmt::Liveness::Live {
        pane_session_id: Some(pane_session_id),
    } = &liveness
    {
        if !pane_session_id.is_empty() {
            return focus(pane_session_id.clone()).await;
        }
    }
    let Some(cli_source) = row.cli_source.clone() else {
        return respond!(
            "not_resumable",
            false,
            Some("The selected session has no known provider.".to_string())
        );
    };
    let provider_id = cli_source.canonical_provider_id();
    let profile = provider_id
        .as_deref()
        .map(crate::agent_registry::lookup_profile_by_id);
    let host_custom_profile = matches!(row.location, crate::agent_sessions::SessionLocation::Host)
        && provider_id
            .as_deref()
            .is_some_and(|id| id.starts_with("custom:"));
    if !host_custom_profile
        && profile.is_none_or(|profile| profile.id == crate::agent_registry::DEFAULT_PROFILE.id)
    {
        return respond!(
            "not_resumable",
            false,
            Some("The selected session provider is unavailable.".to_string())
        );
    }
    let mut action = decide_enter_action(&RowSnapshot {
        origin: row.origin.clone().unwrap_or(SessionOrigin::Unknown),
        liveness,
        key: row.session_id.to_string(),
        cli_source: cli_source.clone(),
        load_session_capability: crate::session_mgmt::LoadSessionCapability::Unknown,
        cli_supports_resume_flag: host_custom_profile
            || matches!(row.location, crate::agent_sessions::SessionLocation::Host)
            || profile.is_some_and(|profile| !profile.resume_flag.is_empty()),
        cli_can_resume_acp_sessions: profile
            .is_some_and(|profile| profile.cli_can_resume_acp_sessions),
        is_wsl: row.location.is_wsl(),
    });
    if matches!(
        action,
        EnterAction::NotResumable {
            reason: crate::session_mgmt::NotResumableReason::LiveWithoutPane
        }
    ) && row
        .origin
        .as_ref()
        .is_none_or(|origin| *origin == SessionOrigin::Unknown)
        && (matches!(row.location, crate::agent_sessions::SessionLocation::Host)
            || profile.is_some_and(|profile| !profile.resume_flag.is_empty()))
    {
        // This is an explicit sidebar activation, not evidence of external
        // ownership. Native hook admission leaves origin unset, which has
        // the same Unknown meaning as the routing snapshot above. A bound
        // pane always keeps the focus-only path.
        action = EnterAction::ResumeCliFlag {
            key: row.session_id.to_string(),
            cli: cli_source.clone(),
        };
    }

    match action {
        EnterAction::Focus { pane_session_id } => focus(pane_session_id).await,
        EnterAction::ResumeInAgentPane { .. } => {
            let provider_id = provider_id.expect("known provider was checked above");
            let (agent_source, wsl_distro) = match &row.location {
                crate::agent_sessions::SessionLocation::Host => ("host", None),
                crate::agent_sessions::SessionLocation::Wsl { distro } => {
                    if !crate::agent_source::is_safe_wsl_distro_name(distro) {
                        return respond!(
                            "resume_agent_pane",
                            false,
                            Some("The selected session has an invalid WSL source.".to_string())
                        );
                    }
                    ("wsl", Some(distro.as_str()))
                }
                crate::agent_sessions::SessionLocation::Unknown => {
                    return respond!(
                        "resume_agent_pane",
                        false,
                        Some("The selected session location is unknown.".to_string())
                    );
                }
            };
            if state
                .registry
                .mark_resume_dispatched_identity(&parsed.identity)
                .await
                .is_none()
            {
                return respond!(
                    "resume_agent_pane",
                    false,
                    Some("The selected session changed before it could be resumed.".to_string())
                );
            }
            let event = serde_json::json!({
                "type": "event",
                "method": "resume_in_new_agent_tab",
                "params": {
                    "sidebar_activation_id": parsed.activation_id,
                    "window_id": parsed.window_id.to_string(),
                    "session_id": row.session_id.to_string(),
                    "cwd": row.cwd.to_string_lossy(),
                    "agent_id": provider_id,
                    "agent_source": agent_source,
                    "wsl_distro": wsl_distro.unwrap_or_default(),
                }
            });
            crate::wt_protocol_events::send(event.to_string());
            respond!("resume_agent_pane", true, None)
        }
        EnterAction::ResumeCliFlag { .. } => {
            let Some(wt) = state.wt.as_ref() else {
                return respond!(
                    "resume_cli",
                    false,
                    Some("Terminal activation service is unavailable.".to_string())
                );
            };
            let provider_id = provider_id.expect("known provider was checked above");
            if provider_id == crate::agent_registry::ANTIGRAVITY_AGENT_ID
                && !crate::agent_sessions::is_safe_cli_resume_id(row.session_id.0.as_ref())
            {
                return respond!(
                    "resume_cli",
                    false,
                    Some("The selected session has an invalid CLI resume identifier.".to_string())
                );
            }
            // This allowlist governs ACP provider spawning. Custom native
            // launches carry no command from the peer: Terminal resolves its
            // configured profile and enforces AllowCustomAgents itself.
            if !host_custom_profile
                && state
                    .allowed_agent_ids
                    .as_ref()
                    .is_some_and(|allowed| !allowed.contains(&provider_id))
            {
                return respond!(
                    "resume_cli",
                    false,
                    Some("The selected session provider is blocked by policy.".to_string())
                );
            }
            if let crate::agent_sessions::SessionLocation::Wsl { distro } = &row.location {
                if provider_id == crate::agent_registry::ANTIGRAVITY_AGENT_ID
                    && !crate::agent_source::is_safe_wsl_distro_name(distro)
                {
                    return respond!(
                        "resume_cli",
                        false,
                        Some("The selected session has an invalid WSL source.".to_string())
                    );
                }
                if !valid_wsl_sidebar_resume_context(distro, &row.cwd) {
                    return respond!(
                        "resume_cli",
                        false,
                        Some(
                            "The selected WSL session has no valid distro or working directory."
                                .to_string()
                        )
                    );
                }
            }
            let Some(mut reservation) = reserve_sidebar_resume(state, parsed) else {
                return respond!(
                    "resume_cli",
                    false,
                    Some("The selected session is already being resumed.".to_string())
                );
            };
            let hook_owned_wsl_resume =
                row.location.is_wsl() && provider_id == crate::agent_registry::ANTIGRAVITY_AGENT_ID;
            if hook_owned_wsl_resume {
                if let Err(error) = wt
                    .request("wsl_cli_resume_capability", serde_json::Value::Null)
                    .await
                {
                    return respond!("resume_cli", false, Some(error.to_string()));
                }
            }
            let mut wsl_runtime = None;
            if let crate::agent_sessions::SessionLocation::Wsl { distro } = &row.location {
                let mut runtime = crate::coordinator::default_delegate_agent_runtimes(
                    Some(&provider_id),
                    None,
                    None,
                )
                .remove(0);
                let source = crate::agent_source::AgentSource::Wsl {
                    distro: distro.clone(),
                };
                // Reserve the identity, not its lifecycle gate, during lookup.
                match crate::coordinator::resolve_delegate_runtime_for_source(&mut runtime, &source)
                    .await
                {
                    Ok(crate::coordinator::WslDelegateResolution::MissingAlias) => {
                        return failed(
                            "resume_cli",
                            anyhow::anyhow!(
                                "the native {} CLI is not installed in WSL distro '{distro}'",
                                crate::agent_registry::lookup_profile_by_id(&provider_id)
                                    .display_name
                            ),
                        );
                    }
                    Ok(_) => {}
                    Err(error) => return failed("resume_cli", error),
                }
                wsl_runtime = Some(runtime);
            }
            // Serialize commit admission with hooks, but do not hold the
            // lifecycle gate over create_tab: a session-start hook can arrive
            // while the terminal is creating the pane and must be able to bind.
            let lifecycle_gate = session_lifecycle_gate(state, &row.session_id).await;
            let lifecycle_guard = lifecycle_gate.lock().await;
            let Some(current) = state.registry.lookup_identity(&parsed.identity).await else {
                return respond!(
                    "resume_cli",
                    false,
                    Some("The selected session is no longer available.".to_string())
                );
            };
            let current_status = current.status.clone().unwrap_or(AgentStatus::Historical);
            if let crate::session_mgmt::Liveness::Live {
                pane_session_id: Some(pane_session_id),
            } = liveness_from_status(&current_status, current.pane_session_id.clone())
            {
                if !pane_session_id.is_empty() {
                    drop(lifecycle_guard);
                    return focus(pane_session_id).await;
                }
            }
            let current_origin = current.origin.clone().unwrap_or(SessionOrigin::Unknown);
            let mut current_action = decide_enter_action(&RowSnapshot {
                origin: current_origin.clone(),
                liveness: liveness_from_status(&current_status, current.pane_session_id.clone()),
                key: current.session_id.to_string(),
                cli_source: current
                    .cli_source
                    .clone()
                    .unwrap_or_else(|| cli_source.clone()),
                load_session_capability: crate::session_mgmt::LoadSessionCapability::Unknown,
                cli_supports_resume_flag: host_custom_profile
                    || matches!(
                        current.location,
                        crate::agent_sessions::SessionLocation::Host
                    )
                    || profile.is_some_and(|profile| !profile.resume_flag.is_empty()),
                cli_can_resume_acp_sessions: profile
                    .is_some_and(|profile| profile.cli_can_resume_acp_sessions),
                is_wsl: current.location.is_wsl(),
            });
            if matches!(
                current_action,
                EnterAction::NotResumable {
                    reason: crate::session_mgmt::NotResumableReason::LiveWithoutPane
                }
            ) && current_origin == SessionOrigin::Unknown
                && (matches!(
                    current.location,
                    crate::agent_sessions::SessionLocation::Host
                ) || profile.is_some_and(|profile| !profile.resume_flag.is_empty()))
            {
                current_action = EnterAction::ResumeCliFlag {
                    key: current.session_id.to_string(),
                    cli: current
                        .cli_source
                        .clone()
                        .unwrap_or_else(|| cli_source.clone()),
                };
            }
            if !reservation.is_current()
                || current.location != row.location
                || !matches!(current_action, EnterAction::ResumeCliFlag { .. })
            {
                return respond!(
                    "not_resumable",
                    false,
                    Some(format!(
                        "The selected session cannot be activated: {:?}.",
                        match current_action {
                            EnterAction::NotResumable { reason } => reason,
                            _ => crate::session_mgmt::NotResumableReason::LiveWithoutPane,
                        }
                    ))
                );
            }
            row = current;
            let commandline = match &row.location {
                crate::agent_sessions::SessionLocation::Host => Ok(String::new()),
                crate::agent_sessions::SessionLocation::Wsl { distro } => {
                    if !valid_wsl_sidebar_resume_context(distro, &row.cwd) {
                        return respond!(
                            "resume_cli",
                            false,
                            Some("The selected WSL session has no valid distro or working directory.".to_string())
                        );
                    }
                    let Some(runtime) = wsl_runtime.as_ref() else {
                        return respond!(
                            "resume_cli",
                            false,
                            Some(
                                "The selected session source changed before it could be resumed."
                                    .to_string()
                            )
                        );
                    };
                    crate::coordinator::build_wsl_delegate_resume_launch(
                        runtime,
                        &row.session_id.to_string(),
                        distro,
                        Some(&row.cwd.to_string_lossy()),
                    )
                }
                crate::agent_sessions::SessionLocation::Unknown => {
                    return respond!(
                        "resume_cli",
                        false,
                        Some("The selected session location is unknown.".to_string())
                    );
                }
            };
            let commandline = match commandline {
                Ok(commandline) => commandline,
                Err(error) => return failed("resume_cli", error),
            };
            let mut params = serde_json::json!({
                "window_id": parsed.window_id,
                "commandline": commandline,
                "background": true,
                "native_agent_provider_id": provider_id,
            });
            if matches!(row.location, crate::agent_sessions::SessionLocation::Host) {
                params["native_profile_resume"] = serde_json::json!({
                    "agent_id": provider_id,
                    "session_id": row.session_id.to_string(),
                });
            }
            if hook_owned_wsl_resume {
                params["wsl_cli_resume"] = serde_json::json!({
                    "session_id": row.session_id.to_string(),
                });
            }
            if matches!(row.location, crate::agent_sessions::SessionLocation::Host)
                && !row.cwd.as_os_str().is_empty()
            {
                params["cwd"] = serde_json::Value::String(row.cwd.to_string_lossy().to_string());
            }
            if let Some(title) = row.title.as_ref().filter(|title| !title.trim().is_empty()) {
                params["title"] = serde_json::Value::String(title.clone());
            }
            reservation.dispatched = true;
            if hook_owned_wsl_resume {
                reservation.track_close();
            }
            drop(lifecycle_guard);
            match wt.request("create_tab", params).await {
                Ok(result) if hook_owned_wsl_resume => {
                    // Terminal already selects the new tab. Its reply reports
                    // the launch only; the session hook owns pane binding.
                    reservation.acknowledge_resume_content(result["resume_content_id"].as_u64());
                    let mut response = respond!("resume_cli", true, None);
                    response.launched = true;
                    response
                }
                Ok(result) => {
                    let lifecycle_guard = lifecycle_gate.lock().await;
                    let Some(pane_session_id) = result
                        .get("session_id")
                        .or_else(|| result.get("SessionId"))
                        .or_else(|| result.get("sessionId"))
                        .and_then(serde_json::Value::as_str)
                        .map(|value| {
                            value
                                .trim()
                                .trim_matches(|ch| ch == '{' || ch == '}')
                                .to_string()
                        })
                        .filter(|value| !value.is_empty())
                    else {
                        drop(lifecycle_guard);
                        return respond!(
                            "resume_cli",
                            false,
                            Some("The created tab did not return a pane ID.".to_string()),
                            Unknown
                        );
                    };
                    let same_binding = || async {
                        state
                            .registry
                            .lookup_identity(&parsed.identity)
                            .await
                            .is_some_and(|current| {
                                current.pane_session_id.as_deref().is_some_and(|pane| {
                                    crate::agent_sessions::pane_key(pane)
                                        == crate::agent_sessions::pane_key(&pane_session_id)
                                })
                            })
                    };
                    // A hook can settle this reservation before the command
                    // returns. Never rebind an old receipt after that pane
                    // has closed or a newer activation has taken ownership.
                    if !reservation.is_current() && !same_binding().await {
                        return respond!(
                            "resume_cli",
                            false,
                            Some(
                                "The resume pane changed before creation was confirmed."
                                    .to_string()
                            ),
                            Unknown
                        );
                    }
                    let binding_changed = state
                        .registry
                        .assign_resume_pane_identity(&parsed.identity, pane_session_id.clone())
                        .await;
                    if let Some(current) = state
                        .registry
                        .lookup_identity(&parsed.identity)
                        .await
                        .filter(|current| {
                            current.status == Some(AgentStatus::Historical)
                                && current.pane_session_id.is_none()
                        })
                    {
                        reservation.release();
                        state.hook_owned.lock().await.remove(&parsed.identity);
                        state.born_bound.lock().await.remove(&row.session_id);
                        drop(lifecycle_guard);
                        tracing::warn!(
                            target: "master",
                            session_id = %row.session_id,
                            pane_session_id,
                            "resume pane failed before the session started"
                        );
                        broadcast_session_status_change(state, None).await;
                        return respond!(
                            "resume_cli",
                            false,
                            Some(format!(
                                "The session could not be resumed: {}",
                                current.last_error.as_deref().unwrap_or("connection failed")
                            ))
                        );
                    }
                    // No change can mean a real hook already established the exact binding.
                    if !binding_changed && !same_binding().await {
                        drop(lifecycle_guard);
                        return respond!(
                            "resume_cli",
                            false,
                            Some(
                                "The created pane could not be bound to the selected session."
                                    .to_string()
                            ),
                            Unknown
                        );
                    }
                    // A new native binding needs the same watcher ownership as
                    // /sessions resume. An earlier hook on this exact pane wins.
                    if binding_changed
                        && matches!(row.location, crate::agent_sessions::SessionLocation::Host)
                        && row.session_universe.is_none()
                        && state
                            .registry
                            .lookup(&row.session_id)
                            .await
                            .is_some_and(|current| {
                                crate::session_registry::SessionIdentity::from_info(&current)
                                    == parsed.identity
                            })
                    {
                        state.hook_owned.lock().await.remove(&parsed.identity);
                        state.born_bound.lock().await.insert(row.session_id.clone());
                    }
                    reservation.release();
                    drop(lifecycle_guard);
                    broadcast_session_status_change(state, None).await;
                    if let Some(binding) = crate::wt_protocol_events::resumed_pane_binding_event(
                        &provider_id,
                        row.session_id.0.as_ref(),
                        &pane_session_id,
                        &row.location,
                        Some(row.cwd.to_string_lossy().as_ref()),
                    ) {
                        crate::wt_protocol_events::send(binding);
                    }
                    let mut response = match wt
                        .request(
                            "focus_pane",
                            serde_json::json!({ "session_id": pane_session_id }),
                        )
                        .await
                    {
                        Ok(_) => respond!("resume_cli", true, None),
                        Err(error) => respond!(
                            "resume_cli",
                            false,
                            Some(format!(
                                "The session was created but could not be focused: {error}"
                            ))
                        ),
                    };
                    response.launched = true;
                    response
                }
                Err(error) => {
                    if !crate::shell::wt_channel::request_outcome_unknown(&error) {
                        reservation.release();
                    } else if hook_owned_wsl_resume {
                        reservation.acknowledge_resume_content(None);
                    }
                    failed("resume_cli", error)
                }
            }
        }
        EnterAction::NotResumable { reason } => respond!(
            "not_resumable",
            false,
            Some(format!(
                "The selected session cannot be activated: {reason:?}."
            ))
        ),
    }
}

/// Pure async handler for the `intellterm.wta/session_hook` ExtRequest.
///
/// Decodes the hook event, dispatches it to the master-side registry reducer
/// (added in Task A), and broadcasts `sessions/changed` to every connected
/// helper when the reducer actually mutated state. Idempotent / no-op events
/// (reducer returned `false`) skip the broadcast to avoid push storms.
///
/// Title refresh: after the reducer applies, we re-check master's row for a
/// "synthetic" title (cwd basename / empty) and try to upgrade it from the
/// agent's raw ACP `session/list` titles. Session management view renders from
/// master's snapshot, so the upgrade must happen here.
///
async fn handle_session_hook(
    state: &Arc<MasterStateInner>,
    event: crate::agent_sessions::SessionEvent,
    is_born_bound: bool,
) -> acp::Result<acp::schema::v1::ExtResponse> {
    if let crate::agent_sessions::SessionEvent::ShellPrompt {
        pane_session_id,
        key,
        context,
    } = &event
    {
        let applied =
            reconcile_master_shell_prompt(state, pane_session_id, context.as_ref(), Some(key))
                .await;
        return Ok(crate::session_registry::build_session_hook_response(
            applied,
        ));
    }
    handle_session_event(
        state,
        event,
        is_born_bound,
        crate::agent_sessions::SessionLocation::Host,
    )
    .await
}

async fn handle_session_event(
    state: &Arc<MasterStateInner>,
    event: crate::agent_sessions::SessionEvent,
    is_born_bound: bool,
    birth_location: crate::agent_sessions::SessionLocation,
) -> acp::Result<acp::schema::v1::ExtResponse> {
    // Split by event kind so field diagnosis of session-state bugs survives at
    // the default release level: terminal/lifecycle transitions (session
    // start/stop, pane closed, connection failed) stay at info; the
    // high-frequency routine events (tool start/stop, notifications, resume
    // bookkeeping) go to debug. Keeps the load-bearing transitions visible
    // without the per-tool flood that dominated the info logs.
    {
        use crate::agent_sessions::SessionEvent;
        // Match on a reference so the level decision borrows rather than
        // consumes `event` (it's used again below for the reducer).
        let lifecycle = matches!(
            &event,
            SessionEvent::SessionStarted { .. }
                | SessionEvent::SessionStopped { .. }
                | SessionEvent::SessionStoppedIfOwner { .. }
                | SessionEvent::SessionUnbound { .. }
                | SessionEvent::ConnectionFailed { .. }
                | SessionEvent::PaneClosed { .. }
        );
        if lifecycle {
            tracing::info!(target: "session_hook", event = ?event, "received helper session hook");
        } else {
            tracing::debug!(target: "session_hook", event = ?event, "received helper session hook");
        }
    }

    let activity_only = session_event_is_activity_only(&event);
    let status_key = session_event_status_key(state, &event).await;
    let (applied, refresh_key) =
        apply_master_session_event(state, event, is_born_bound, birth_location).await;
    if applied {
        broadcast_session_status_change(
            state,
            status_key.as_deref().filter(|_| applied && activity_only),
        )
        .await;
    }
    if let Some(key) = refresh_key {
        try_refresh_title_via_acp(state, &acp::schema::v1::SessionId::new(key)).await;
    }

    Ok(crate::session_registry::build_session_hook_response(
        applied,
    ))
}

/// Apply one session event to master's authoritative registry without
/// broadcasting. Both helper-originated bookkeeping and master-routed COM
/// hooks use this boundary so watcher ownership and title refresh cannot drift.
///
/// Returns the reducer result and the optional key whose title may need an ACP
/// refresh. The caller chooses whether to await that refresh (helper request
/// path) or schedule it after returning to the COM event loop.
async fn apply_master_session_event(
    state: &MasterStateInner,
    event: crate::agent_sessions::SessionEvent,
    is_born_bound: bool,
    birth_location: crate::agent_sessions::SessionLocation,
) -> (bool, Option<String>) {
    let resume_binding = match &event {
        crate::agent_sessions::SessionEvent::SessionStarted {
            key,
            pane_session_id,
            ..
        }
        | crate::agent_sessions::SessionEvent::ResumePaneAssigned {
            key,
            pane_session_id,
        } => Some((key.clone(), pane_session_id.clone())),
        _ => None,
    };
    let result =
        apply_master_session_event_inner(state, event, is_born_bound, birth_location).await;
    if let Some((session_id, pane_session_id)) = resume_binding {
        release_pending_sidebar_resume_for_binding(state, &session_id, &pane_session_id).await;
    }
    result
}

async fn apply_master_session_event_inner(
    state: &MasterStateInner,
    mut event: crate::agent_sessions::SessionEvent,
    is_born_bound: bool,
    birth_location: crate::agent_sessions::SessionLocation,
) -> (bool, Option<String>) {
    use crate::agent_sessions::{pane_key, SessionEvent};
    use crate::session_registry::{HistoryRowKey, SessionIdentity};

    bind_interaction_epoch(&state.interactions, &mut event);
    if let crate::agent_sessions::SessionEvent::QualifiedHook {
        identity,
        pane_session_id,
        ..
    } = &event
    {
        let identity = identity.clone();
        let Some(row) = state.registry.lookup_identity(&identity).await else {
            return (false, None);
        };
        let Some(cli_source) = row.cli_source.as_ref() else {
            return (false, None);
        };
        let mut source = serde_json::json!({});
        if let crate::agent_sessions::SessionLocation::Wsl { distro } = &row.location {
            source["wsl_distro"] = serde_json::json!(distro);
        }
        if validate_master_hook_source(
            state,
            &source,
            identity.session_id.0.as_ref(),
            pane_session_id,
            cli_source,
        )
        .await
        .is_err()
        {
            return (false, None);
        }
        let gate = session_lifecycle_gate(state, &identity.session_id).await;
        let _guard = gate.lock().await;
        let applied = state.registry.apply_event(event).await;
        if applied
            && state
                .registry
                .lookup_identity(&identity)
                .await
                .is_some_and(|row| {
                    crate::session_registry::SessionIdentity::from_info(&row) == identity
                })
        {
            state.hook_owned.lock().await.insert(identity.clone());
            state.born_bound.lock().await.remove(&identity.session_id);
        }
        return (applied, None);
    }
    if matches!(
        &event,
        crate::agent_sessions::SessionEvent::ToolStarting { .. }
            | crate::agent_sessions::SessionEvent::ToolCompleted { .. }
            | crate::agent_sessions::SessionEvent::ToolReturned { .. }
            | crate::agent_sessions::SessionEvent::Notification { .. }
            | crate::agent_sessions::SessionEvent::InteractionNotification { .. }
    ) {
        if let Some(key) = session_event_key(&event) {
            if state
                .registry
                .snapshot()
                .await
                .iter()
                .filter(|row| row.session_id.0.as_ref() == key)
                .take(2)
                .count()
                > 1
            {
                return (false, None);
            }
        }
    }
    if let crate::agent_sessions::SessionEvent::QualifiedResume {
        identity,
        event: resume,
    } = &event
    {
        let identity = identity.clone();
        let failed = matches!(
            resume,
            crate::agent_sessions::QualifiedResumeEvent::Failed { .. }
        );
        let gate = session_lifecycle_gate(state, &identity.session_id).await;
        let _guard = gate.lock().await;
        if matches!(
            resume,
            crate::agent_sessions::QualifiedResumeEvent::Dispatched
        ) && state.hook_owned.lock().await.contains(&identity)
            && state.registry.has_in_use_hook_pane_owner(&identity).await
        {
            return (false, None);
        }
        let applied = state.registry.apply_event(event).await;
        if applied && state.registry.lookup_identity(&identity).await.is_some() {
            state.hook_owned.lock().await.remove(&identity);
            if failed {
                state.born_bound.lock().await.remove(&identity.session_id);
            } else {
                state.born_bound.lock().await.insert(identity.session_id);
            }
        }
        return (applied, None);
    }
    if matches!(
        &event,
        crate::agent_sessions::SessionEvent::SessionRenamed { .. }
    ) {
        return (state.registry.apply_event(event).await, None);
    }
    // Capture the session key BEFORE moving `event` into the reducer so
    // we can dispatch the post-apply title refresh against the right
    // row. Pane-keyed variants (PaneClosed, ConnectionFailed) don't
    // carry a session key — they only transition the row to Ended /
    // Error, where the title is whatever it already was, so skipping
    // the refresh is fine.
    let refresh_key = session_event_key(&event).map(str::to_owned);
    if matches!(
        &event,
        crate::agent_sessions::SessionEvent::ResumeDispatched { .. }
            | crate::agent_sessions::SessionEvent::ResumePaneAssigned { .. }
            | crate::agent_sessions::SessionEvent::ResumeFailed { .. }
    ) && if let Some(key) = &refresh_key {
        state
            .registry
            .snapshot()
            .await
            .iter()
            .filter(|row| row.session_id.to_string() == *key)
            .take(2)
            .count()
            > 1
    } else {
        true
    } {
        return (false, None);
    }

    if matches!(
        &event,
        crate::agent_sessions::SessionEvent::ResumeFailed { .. }
    ) {
        let Some(key) = &refresh_key else {
            return (false, None);
        };
        let sid = acp::schema::v1::SessionId::new(key.clone());
        let gate = session_lifecycle_gate(state, &sid).await;
        let _gate_guard = gate.lock().await;
        let applied = state.registry.apply_event(event).await;
        if applied {
            state
                .hook_owned
                .lock()
                .await
                .retain(|identity| identity.session_id != sid);
            state.born_bound.lock().await.remove(&sid);
        }
        return (applied, refresh_key);
    }

    // Resume binding events (`ResumeDispatched` / `ResumePaneAssigned`) are the
    // hook-free born-bound binding for `/sessions` resume (published over the
    // generic `session_hook` method by the helper). Treat them as binding-only —
    // same as a #266 delegate registration — so the watcher can still supply
    // status for a resumed session when no real hook is installed. Without this
    // they'd mark the session `hook_owned` and the resumed row would sit at Idle
    // forever (the delegate path already works because it uses the dedicated
    // born-bound method).
    let binding_only = is_born_bound
        || matches!(
            &event,
            crate::agent_sessions::SessionEvent::ResumeDispatched { .. }
                | crate::agent_sessions::SessionEvent::ResumePaneAssigned { .. }
        );

    if let Some(key) = &refresh_key {
        let sid = acp::schema::v1::SessionId::new(key.clone());
        let hook_start = match &event {
            SessionEvent::SessionStarted {
                cli_source,
                pane_session_id,
                ..
            } if !binding_only => {
                let identity = SessionIdentity {
                    session_id: sid.clone(),
                    history_key: cli_source.canonical_provider_id().and_then(|provider| {
                        HistoryRowKey::new(provider, birth_location.clone(), key, None)
                    }),
                };
                Some((identity, pane_session_id.as_str()))
            }
            _ => None,
        };
        // Ownership and the reducer transition are one per-session operation.
        // In particular, a direct COM SessionStarted may beat the helper's late
        // ResumePaneAssigned callback. That binding event is then a reducer
        // no-op and must NOT downgrade the current hook-owned generation to
        // born-bound (which would let the watcher overwrite live hook state).
        let gate = session_lifecycle_gate(state, &sid).await;
        let _gate_guard = gate.lock().await;

        if binding_only {
            // A delayed restore birth may arrive after the CLI's real hook.
            // Do not demote that live generation to watcher-owned or replace
            // its title/cwd with the persisted layout's older metadata.
            let mut preserve_live_binding = false;
            let mut preserved_hook_identity = None;
            if is_born_bound {
                if let crate::agent_sessions::SessionEvent::SessionStarted {
                    pane_session_id, ..
                } = &event
                {
                    if let Some(row) = state.registry.lookup(&sid).await {
                        if row.pane_session_id.as_deref().is_some_and(|pane| {
                            crate::agent_sessions::pane_key(pane)
                                == crate::agent_sessions::pane_key(pane_session_id)
                        }) && matches!(
                            row.status,
                            Some(
                                crate::agent_sessions::AgentStatus::Idle
                                    | crate::agent_sessions::AgentStatus::Working
                                    | crate::agent_sessions::AgentStatus::Attention
                            )
                        ) && (state
                            .hook_owned
                            .lock()
                            .await
                            .contains(&crate::session_registry::SessionIdentity::from_info(&row))
                            || state.born_bound.lock().await.contains(&sid))
                        {
                            preserve_live_binding = true;
                            preserved_hook_identity =
                                Some(crate::session_registry::SessionIdentity::from_info(&row));
                        }
                    }
                }
            }
            // A born-bound registration and ResumeDispatched explicitly mark a
            // new hook-free generation even when their reducer transition is a
            // no-op (for example the history row has not arrived yet, or was
            // already optimistic-Idle). ResumePaneAssigned is different: it is
            // only a late binding callback, and a no-op means a real hook
            // already won the race and owns the current generation.
            let starts_new_generation = is_born_bound
                || matches!(
                    &event,
                    crate::agent_sessions::SessionEvent::ResumeDispatched { .. }
                );
            let (applied, native_pane_owned) = if is_born_bound {
                let result = state
                    .registry
                    .apply_born_bound_event(event, birth_location, preserve_live_binding)
                    .await;
                if result.rejected {
                    return (false, None);
                }
                (result.applied, result.native_pane_owned)
            } else {
                (state.registry.apply_event(event).await, false)
            };
            if preserve_live_binding {
                if let (Some(previous), Some(row)) =
                    (preserved_hook_identity, state.registry.lookup(&sid).await)
                {
                    let current = crate::session_registry::SessionIdentity::from_info(&row);
                    if previous != current {
                        let mut hook_owned = state.hook_owned.lock().await;
                        if hook_owned.remove(&previous) {
                            hook_owned.insert(current);
                        }
                    }
                }
                return (applied, None);
            }
            if applied || (starts_new_generation && !native_pane_owned) {
                // A real binding transition starts a hook-free generation: the
                // watcher may supply activity but may not re-bind the pane.
                state
                    .hook_owned
                    .lock()
                    .await
                    .retain(|identity| identity.session_id != sid);
                state.born_bound.lock().await.insert(sid.clone());
            }
            return (
                applied,
                if native_pane_owned && !applied {
                    None
                } else {
                    refresh_key
                },
            );
        } else {
            if let Some((final_identity, pane_session_id)) = hook_start {
                let previous = state
                    .registry
                    .lookup_active_by_pane(pane_session_id)
                    .await
                    .filter(|row| row.session_id == sid)
                    .map(|row| SessionIdentity::from_info(&row));
                let applied = state.registry.apply_hook_start(event, birth_location).await;
                if !applied {
                    return (false, None);
                }
                if state
                    .registry
                    .lookup_identity(&final_identity)
                    .await
                    .is_some()
                {
                    let rekeyed = match previous {
                        Some(previous) if previous != final_identity => {
                            (state.registry.lookup_identity(&previous).await.is_none())
                                .then_some(previous)
                        }
                        _ => None,
                    };
                    let mut owners = state.hook_owned.lock().await;
                    if let Some(previous) = rekeyed {
                        owners.remove(&previous);
                    }
                    owners.insert(final_identity);
                    drop(owners);
                    state.born_bound.lock().await.remove(&sid);
                }
                return (true, refresh_key);
            }

            if matches!(
                &event,
                SessionEvent::SessionStopped { .. }
                    | SessionEvent::SessionStoppedIfOwner { .. }
                    | SessionEvent::SessionUnbound { .. }
            ) {
                // Legacy helper requests have no qualified key. Resolve under
                // the raw lifecycle barrier, then retire only the resolved row.
                let requested = match &event {
                    SessionEvent::SessionUnbound {
                        pane_session_id, ..
                    } => Some(pane_session_id.as_str()),
                    SessionEvent::SessionStoppedIfOwner {
                        pane_session_id, ..
                    } => pane_session_id.as_deref(),
                    _ => None,
                };
                let row = if let Some(pane) = requested {
                    let Some(owner) = state.registry.lookup_active_by_pane(pane).await else {
                        return (false, None);
                    };
                    if owner.session_id != sid {
                        return (false, None);
                    }
                    Some(owner)
                } else {
                    state.registry.lookup(&sid).await
                };
                if let Some(row) = row {
                    let identity = SessionIdentity::from_info(&row);
                    if let Some(pane) = row.pane_session_id.as_deref() {
                        if matches!(
                            &event,
                            SessionEvent::SessionStoppedIfOwner {
                                pane_session_id: None,
                                ..
                            }
                        ) {
                            return (false, None);
                        }
                        let applied = state
                            .registry
                            .apply_exact_hook_lifecycle(&identity, &pane_key(pane), event)
                            .await;
                        if applied {
                            state.hook_owned.lock().await.insert(identity);
                            state.born_bound.lock().await.remove(&sid);
                        }
                        return (applied, refresh_key);
                    }
                }
            }

            // Legacy activity and unbound lifecycle events still use the raw
            // reducer. They cannot select among colliding qualified rows.
            //
            // `SessionStopped` deliberately cannot materialize an unseen row
            // (the cwd-basename ghost fix), so do not leave an ownership claim
            // behind for that same no-op.
            let unseen_terminal = matches!(
                &event,
                crate::agent_sessions::SessionEvent::SessionStopped { .. }
                    | crate::agent_sessions::SessionEvent::SessionStoppedIfOwner { .. }
                    | crate::agent_sessions::SessionEvent::SessionUnbound { .. }
            ) && state.registry.lookup(&sid).await.is_none();
            let applied = state.registry.apply_event(event).await;
            if !unseen_terminal {
                if let Some(row) = state.registry.lookup(&sid).await {
                    state
                        .hook_owned
                        .lock()
                        .await
                        .insert(crate::session_registry::SessionIdentity::from_info(&row));
                    state.born_bound.lock().await.remove(&sid);
                } else {
                    state.hook_owned.lock().await.insert(
                        crate::session_registry::SessionIdentity::legacy(sid.clone()),
                    );
                }
            }
            return (applied, refresh_key);
        }
    }

    let applied = state.registry.apply_event(event).await;
    (applied, refresh_key)
}

async fn session_event_status_key(
    state: &MasterStateInner,
    event: &crate::agent_sessions::SessionEvent,
) -> Option<String> {
    if let Some(key) = session_event_key(event) {
        return Some(key.to_string());
    }

    let pane_session_id = match event {
        crate::agent_sessions::SessionEvent::PaneClosed { pane_session_id }
        | crate::agent_sessions::SessionEvent::ConnectionFailed {
            pane_session_id, ..
        } => pane_session_id,
        _ => return None,
    };
    state
        .registry
        .snapshot()
        .await
        .into_iter()
        .find(|row| {
            row.pane_session_id.as_deref().is_some_and(|pane| {
                crate::agent_sessions::pane_key(pane)
                    == crate::agent_sessions::pane_key(pane_session_id)
            })
        })
        .map(|row| row.session_id.0.to_string())
}

/// Handle a #266 *born-bound* registration (delegate `?<prompt>` / resume).
///
/// Applies the event exactly like [`handle_session_hook`] (binding-only), then —
/// for a WSL delegate — stamps the freshly-created row `SessionLocation::Wsl {
/// distro }`. The `SessionStarted` reducer defaults every row to `Host`, so
/// without this a born-bound WSL delegate row would render without the distro
/// suffix the session view already shows for in-distro rows.
/// Re-broadcasts `sessions/changed` only when the location actually changed, so
/// the host path (no distro) adds no extra push.
async fn handle_session_born_bound(
    state: &Arc<MasterStateInner>,
    event: crate::agent_sessions::SessionEvent,
    wsl_distro: Option<String>,
) -> acp::Result<acp::schema::v1::ExtResponse> {
    let location =
        wsl_distro
            .as_ref()
            .map_or(crate::agent_sessions::SessionLocation::Host, |distro| {
                crate::agent_sessions::SessionLocation::Wsl {
                    distro: distro.clone(),
                }
            });
    handle_session_event(state, event, true, location).await
}

/// Apply one watcher-emitted session event to master's registry and, if it
/// changed state, broadcast `sessions/changed` so helpers refetch.
///
/// File activity is a status fallback for sessions whose binding is already
/// known. Bindings come from born-bound launches or real hooks.
/// Events are routed as:
///   1. `hook_owned` (a real hook / ACP agent-pane event owns binding) → drop
///      the legacy watcher fallback; native activity is arbitrated by the registry;
///   2. `born_bound` (already pane-bound) → apply STATUS only, without
///      touching the pane binding; or
///   3. anything else (a user-typed CLI, or a machine-wide copilot/claude in
///      VS Code / another terminal) → drop — we can't bind it to an IT pane.
async fn apply_watcher_event(
    state: &Arc<MasterStateInner>,
    emitted: crate::session_watcher::Emitted,
) {
    let sid = acp::schema::v1::SessionId::new(emitted.key.clone());
    let gate = session_lifecycle_gate(state, &sid).await;
    let guard = gate.lock().await;
    // Native OFF ownership is qualified registry state, not a raw-id admission
    // into the legacy born-bound map. It also supersedes stale hook ownership.
    if let Some(applied) = state
        .registry
        .apply_native_watcher_activity(&emitted.cli, &emitted.key, emitted.event.clone())
        .await
    {
        drop(guard);
        if applied {
            broadcast_session_status_change(state, None).await;
            try_refresh_title_via_acp(state, &sid).await;
        }
        return;
    }

    let activity_only = session_event_is_activity_only(&emitted.event);
    let applied = {
        if !state.born_bound.lock().await.contains(&sid) {
            return;
        }

        // Watcher records are native, provider-specific evidence. A raw ID
        // alone cannot identify a WSL, ACP, or colliding history row.
        let Some(row) = state.registry.lookup(&sid).await else {
            return;
        };
        if state
            .hook_owned
            .lock()
            .await
            .contains(&crate::session_registry::SessionIdentity::from_info(&row))
        {
            return;
        }
        if row.location != crate::agent_sessions::SessionLocation::Host
            || row.session_universe.is_some()
            || row.origin == Some(crate::agent_sessions::SessionOrigin::AgentPane)
            || row.cli_source.as_ref() != Some(&emitted.cli)
        {
            return;
        }
        state.registry.apply_event(emitted.event).await
    };
    drop(guard);
    if applied {
        broadcast_session_status_change(
            state,
            Some(emitted.key.as_str()).filter(|_| activity_only),
        )
        .await;
    }
    try_refresh_title_via_acp(state, &sid).await;
}

fn build_agent_sessions_retired_event(
    operation_id: &str,
    reason: &str,
    failed_tabs: &[String],
    unattributed_failures: &[String],
) -> serde_json::Value {
    let mut event = serde_json::json!({
        "type": "event",
        "method": "agent_sessions_retired",
        "params": {
            "operation_id": operation_id,
            "success": failed_tabs.is_empty() && unattributed_failures.is_empty(),
            "reason": reason,
            "failed_tabs": failed_tabs,
        }
    });
    if !unattributed_failures.is_empty() {
        event["params"]["unattributed_failures"] = serde_json::json!({
            "count": unattributed_failures.len(),
            "helpers": unattributed_failures,
        });
    }
    event
}

fn publish_agent_sessions_retired(_state: &MasterStateInner, event: serde_json::Value) {
    #[cfg(test)]
    {
        if let Ok(mut completion_tx) = _state.retirement_completion_tx.try_lock() {
            if let Some(completion_tx) = completion_tx.as_mut() {
                let _ = completion_tx.send(event);
                return;
            }
        }
    }
    crate::wt_protocol_events::send(event.to_string());
}

fn resolve_tab_retirement_id(rekeys: &HashMap<String, String>, tab_id: &str) -> String {
    let mut current = tab_id;
    for _ in 0..=rekeys.len() {
        let Some(next) = rekeys.get(current) else {
            return current.to_string();
        };
        current = next;
    }
    current.to_string()
}

async fn current_tab_retirement_id(state: &MasterStateInner, tab_id: &str) -> String {
    let _ownership_guard = state.tab_ownership_gate.lock().await;
    let rekeys = state.tab_retirement_rekeys.lock().await;
    resolve_tab_retirement_id(&rekeys, tab_id)
}

async fn begin_tab_retirement(
    state: &MasterStateInner,
    tab_id: &str,
) -> Option<TabRetirementTarget> {
    let _ownership_guard = state.tab_ownership_gate.lock().await;
    let connected_helpers = state.connected_helpers.lock().await.clone();
    let helper_meta = state.helper_meta.lock().await;
    let pending_helpers = state.pending_session_helpers.lock().await;
    let mut outgoing_helpers = HashSet::new();
    let mut ownerless_helpers = Vec::new();
    for helper_id in &connected_helpers {
        let published_owner = pending_helpers
            .get(helper_id)
            .and_then(Option::as_deref)
            .or_else(|| {
                helper_meta
                    .get(helper_id)
                    .and_then(|recovery| recovery.owner_tab_id.as_deref())
            });
        match published_owner {
            Some(owner_tab_id) if owner_tab_id == tab_id => {
                outgoing_helpers.insert(*helper_id);
            }
            Some(_) => {}
            None => ownerless_helpers.push(*helper_id),
        }
    }
    drop(pending_helpers);
    drop(helper_meta);
    {
        let mut unresolved = state.unresolved_owner_retirements.lock().await;
        for helper_id in ownerless_helpers {
            unresolved
                .entry(helper_id)
                .or_insert_with(|| OwnerlessRetirementSafety::Targets(HashSet::new()))
                .record(tab_id);
        }
    }
    {
        let mut fences = state.tab_retirement_fences.lock().await;
        let fence = fences
            .entry(tab_id.to_string())
            .or_insert_with(|| TabRetirementFence {
                phase: TabRetirementPhase::Fencing,
                active_operations: 0,
                outgoing_helpers: HashSet::new(),
            });
        fence.phase = TabRetirementPhase::Fencing;
        fence.active_operations += 1;
        fence.outgoing_helpers.extend(outgoing_helpers);
    }

    let helper_id = state
        .helper_meta
        .lock()
        .await
        .iter()
        .find_map(|(helper_id, recovery)| {
            (recovery.owner_tab_id.as_deref() == Some(tab_id)).then_some(*helper_id)
        });
    let helper_id =
        if helper_id.is_some() {
            helper_id
        } else {
            state.pending_session_helpers.lock().await.iter().find_map(
                |(helper_id, owner_tab_id)| {
                    (owner_tab_id.as_deref() == Some(tab_id)).then_some(*helper_id)
                },
            )
        };
    let (helper_id, resolved_from_orphan) = if helper_id.is_some() {
        (helper_id, false)
    } else {
        (
            state
                .orphaned_tabs
                .lock()
                .await
                .get(tab_id)
                .map(|(_, helper_id, _)| *helper_id),
            true,
        )
    };
    if let Some(helper_id) = helper_id {
        let requires_future_disconnect =
            !resolved_from_orphan || connected_helpers.contains(&helper_id);
        let mut fences = state.tab_retirement_fences.lock().await;
        let fence = fences
            .get_mut(tab_id)
            .expect("retirement fence was inserted under the ownership gate");
        // Ownership is now authoritative; unrelated helpers that happened to
        // be connected at the generation boundary must not keep this tab's
        // completed fence alive after its actual helper disconnects.
        fence.outgoing_helpers.clear();
        if requires_future_disconnect {
            fence.outgoing_helpers.insert(helper_id);
            state.closing_session_helpers.lock().await.insert(helper_id);
            state
                .destructive_session_helpers
                .lock()
                .await
                .insert(helper_id);
        }
        state
            .active_retirement_helpers
            .lock()
            .await
            .insert(helper_id);
        Some(TabRetirementTarget {
            helper_id,
            requires_future_disconnect,
        })
    } else {
        None
    }
}

async fn complete_tab_retirement(state: &MasterStateInner, tab_id: &str) {
    let _ownership_guard = state.tab_ownership_gate.lock().await;
    let current_tab_id = {
        let rekeys = state.tab_retirement_rekeys.lock().await;
        resolve_tab_retirement_id(&rekeys, tab_id)
    };
    let mut fences = state.tab_retirement_fences.lock().await;
    let (remove, operation_complete) = if let Some(fence) = fences.get_mut(&current_tab_id) {
        fence.active_operations = fence.active_operations.saturating_sub(1);
        if fence.active_operations == 0 {
            fence.phase = TabRetirementPhase::CompletedAwaitingDisconnect;
        }
        (
            fence.active_operations == 0 && fence.outgoing_helpers.is_empty(),
            fence.active_operations == 0,
        )
    } else {
        (false, true)
    };
    if remove {
        fences.remove(&current_tab_id);
    }
    drop(fences);
    if operation_complete {
        let mut rekeys = state.tab_retirement_rekeys.lock().await;
        let completed_aliases = rekeys
            .keys()
            .filter(|alias| resolve_tab_retirement_id(&rekeys, alias) == current_tab_id)
            .cloned()
            .collect::<Vec<_>>();
        for alias in completed_aliases {
            rekeys.remove(&alias);
        }
    }
}

struct CapturedRetirementSession {
    session_id: acp::schema::v1::SessionId,
    agent: Arc<AgentCli>,
    source: CapturedRetirementSessionSource,
}

enum CapturedRetirementSessionSource {
    Route(HelperRoute),
    Orphan {
        tab_id: String,
        agent_key: AgentCmdKey,
    },
}

struct CapturedHelperRetirement {
    helper_id: HelperId,
    owner_tab_id: Option<String>,
    sessions: Vec<CapturedRetirementSession>,
    logical_fallback_required: bool,
}

struct AllRetirementTargets {
    helpers: Vec<CapturedHelperRetirement>,
    orphaned_tabs: Vec<String>,
    ownerless_orphans: Vec<(AgentCmdKey, acp::schema::v1::SessionId)>,
}

async fn capture_helper_retirements(
    state: &MasterStateInner,
    helper_ids: &HashSet<HelperId>,
) -> (Vec<CapturedHelperRetirement>, HashSet<String>) {
    let agents_by_instance = state
        .agents
        .lock()
        .await
        .values()
        .filter_map(|cell| cell.get().cloned())
        .map(|agent| (agent.instance_id, agent))
        .collect::<HashMap<_, _>>();
    let agents_by_key = agents_by_instance
        .values()
        .map(|agent| (agent.cmd_key.clone(), Arc::clone(agent)))
        .collect::<HashMap<_, _>>();
    let mut sessions_by_helper: HashMap<HelperId, Vec<CapturedRetirementSession>> = HashMap::new();
    for (session_id, route) in state.session_to_helper.lock().await.iter() {
        if helper_ids.contains(&route.helper_id) {
            if let Some(agent) = agents_by_instance.get(&route.agent_instance_id) {
                sessions_by_helper.entry(route.helper_id).or_default().push(
                    CapturedRetirementSession {
                        session_id: session_id.clone(),
                        agent: Arc::clone(agent),
                        source: CapturedRetirementSessionSource::Route(route.clone()),
                    },
                );
            }
        }
    }
    let helper_meta = state.helper_meta.lock().await;
    let pending_helpers = state.pending_session_helpers.lock().await;
    let orphaned_tabs = state.orphaned_tabs.lock().await;
    let mut captured_orphaned_tabs = HashSet::new();
    let mut unclosable_helpers = HashSet::new();
    for (tab_id, (agent_key, helper_id, session_id)) in orphaned_tabs.iter() {
        if !helper_ids.contains(helper_id) {
            continue;
        }
        let Some(agent) = agents_by_key.get(agent_key) else {
            unclosable_helpers.insert(*helper_id);
            continue;
        };
        let sessions = sessions_by_helper.entry(*helper_id).or_default();
        let already_captured = sessions.iter().any(|session| {
            session.session_id == *session_id && session.agent.instance_id == agent.instance_id
        });
        if !already_captured {
            sessions.push(CapturedRetirementSession {
                session_id: session_id.clone(),
                agent: Arc::clone(agent),
                source: CapturedRetirementSessionSource::Orphan {
                    tab_id: tab_id.clone(),
                    agent_key: agent_key.clone(),
                },
            });
        }
        captured_orphaned_tabs.insert(tab_id.clone());
    }
    let helpers = helper_ids
        .iter()
        .copied()
        .map(|helper_id| {
            let owner_tab_id = pending_helpers
                .get(&helper_id)
                .and_then(Clone::clone)
                .or_else(|| {
                    helper_meta
                        .get(&helper_id)
                        .and_then(|meta| meta.owner_tab_id.clone())
                })
                .or_else(|| {
                    orphaned_tabs.iter().find_map(|(tab_id, (_, owner, _))| {
                        (*owner == helper_id).then_some(tab_id.clone())
                    })
                });
            CapturedHelperRetirement {
                helper_id,
                owner_tab_id,
                sessions: sessions_by_helper.remove(&helper_id).unwrap_or_default(),
                logical_fallback_required: unclosable_helpers.contains(&helper_id),
            }
        })
        .collect();
    (helpers, captured_orphaned_tabs)
}

async fn begin_all_retirement(state: &MasterStateInner) -> AllRetirementTargets {
    let _ownership_guard = state.tab_ownership_gate.lock().await;
    let outgoing_helpers = state.connected_helpers.lock().await.clone();
    {
        let mut fence = state.all_retirement_fence.lock().await;
        fence.active_operations += 1;
        fence
            .outgoing_helpers
            .extend(outgoing_helpers.iter().copied());
    }
    state
        .closing_session_helpers
        .lock()
        .await
        .extend(outgoing_helpers.iter().copied());
    state
        .destructive_session_helpers
        .lock()
        .await
        .extend(outgoing_helpers.iter().copied());
    state
        .active_retirement_helpers
        .lock()
        .await
        .extend(outgoing_helpers.iter().copied());
    let (helpers, captured_orphaned_tabs) =
        capture_helper_retirements(state, &outgoing_helpers).await;

    let orphaned_tabs_guard = state.orphaned_tabs.lock().await;
    let owned_orphans = orphaned_tabs_guard
        .values()
        .map(|(agent_key, _, session_id)| (agent_key.clone(), session_id.clone()))
        .collect::<HashSet<_>>();
    let orphaned_tabs = orphaned_tabs_guard
        .keys()
        .filter(|tab_id| !captured_orphaned_tabs.contains(*tab_id))
        .cloned()
        .collect();
    let routed_sessions = state
        .session_to_helper
        .lock()
        .await
        .keys()
        .cloned()
        .collect::<HashSet<_>>();
    let ownerless_orphans = state
        .orphaned_sessions
        .lock()
        .await
        .iter()
        .flat_map(|(agent_key, sessions)| {
            sessions.iter().filter_map(|session_id| {
                (!owned_orphans.contains(&(agent_key.clone(), session_id.clone()))
                    && !routed_sessions.contains(session_id))
                .then_some((agent_key.clone(), session_id.clone()))
            })
        })
        .collect();
    AllRetirementTargets {
        helpers,
        orphaned_tabs,
        ownerless_orphans,
    }
}

async fn finish_all_retirement_batch(
    state: &MasterStateInner,
    processed: &HashSet<HelperId>,
) -> Option<HashSet<HelperId>> {
    let _ownership_guard = state.tab_ownership_gate.lock().await;
    let mut fence = state.all_retirement_fence.lock().await;
    let remaining = fence
        .outgoing_helpers
        .difference(processed)
        .copied()
        .collect::<HashSet<_>>();
    if !remaining.is_empty() {
        return Some(remaining);
    }
    fence.active_operations = fence.active_operations.saturating_sub(1);
    if fence.active_operations == 0 {
        fence.outgoing_helpers.clear();
    }
    None
}

async fn register_connected_helper(state: &MasterStateInner, helper_id: HelperId) {
    let _ownership_guard = state.tab_ownership_gate.lock().await;
    state.connected_helpers.lock().await.insert(helper_id);
    let outgoing = {
        let mut fence = state.all_retirement_fence.lock().await;
        if fence.active_operations == 0 {
            false
        } else {
            fence.outgoing_helpers.insert(helper_id);
            true
        }
    };
    if outgoing {
        state.closing_session_helpers.lock().await.insert(helper_id);
        state
            .destructive_session_helpers
            .lock()
            .await
            .insert(helper_id);
        state
            .active_retirement_helpers
            .lock()
            .await
            .insert(helper_id);
    }
}

fn merge_retirement_cleanup(
    current: ReplacedSessionCleanup,
    next: ReplacedSessionCleanup,
) -> ReplacedSessionCleanup {
    if current == ReplacedSessionCleanup::LogicalFallback
        || next == ReplacedSessionCleanup::LogicalFallback
    {
        ReplacedSessionCleanup::LogicalFallback
    } else if current == ReplacedSessionCleanup::PhysicallyClosed
        || next == ReplacedSessionCleanup::PhysicallyClosed
    {
        ReplacedSessionCleanup::PhysicallyClosed
    } else {
        ReplacedSessionCleanup::NotOwned
    }
}

fn retirement_pending_timeout(state: &MasterStateInner) -> std::time::Duration {
    #[cfg(test)]
    {
        state.retirement_pending_timeout
    }
    #[cfg(not(test))]
    {
        let _ = state;
        SESSION_CLOSE_TIMEOUT
    }
}

fn retirement_remaining(deadline: tokio::time::Instant) -> std::time::Duration {
    deadline.saturating_duration_since(tokio::time::Instant::now())
}

fn schedule_deferred_tab_orphan_cleanup(
    state: &Arc<MasterStateInner>,
    agent_key: AgentCmdKey,
    helper_id: HelperId,
    session_id: acp::schema::v1::SessionId,
) {
    let state = Arc::clone(state);
    tokio::task::spawn_local(async move {
        let gate = session_lifecycle_gate(&state, &session_id).await;
        let gate_result = tokio::time::timeout(SESSION_CLOSE_TIMEOUT, gate.lock()).await;
        if let Ok(_guard) = gate_result {
            let orphan_tab_id =
                state
                    .orphaned_tabs
                    .lock()
                    .await
                    .iter()
                    .find_map(|(tab_id, current)| {
                        (current == &(agent_key.clone(), helper_id, session_id.clone()))
                            .then_some(tab_id.clone())
                    });
            let orphan_session_is_current = state
                .orphaned_sessions
                .lock()
                .await
                .get(&agent_key)
                .is_some_and(|sessions| sessions.contains(&session_id));
            if let Some(orphan_tab_id) = orphan_tab_id.filter(|_| orphan_session_is_current) {
                let rebound = state
                    .session_to_helper
                    .lock()
                    .await
                    .contains_key(&session_id);
                state.orphaned_tabs.lock().await.remove(&orphan_tab_id);
                let mut orphaned_sessions = state.orphaned_sessions.lock().await;
                if let Some(sessions) = orphaned_sessions.get_mut(&agent_key) {
                    sessions.remove(&session_id);
                    if sessions.is_empty() {
                        orphaned_sessions.remove(&agent_key);
                    }
                }
                drop(orphaned_sessions);
                if !rebound {
                    retire_unbound_session_state_gate_held(&state, &session_id).await;
                    let _ownership_guard = state.tab_ownership_gate.lock().await;
                    let remove_meta =
                        state
                            .helper_meta
                            .lock()
                            .await
                            .get(&helper_id)
                            .is_some_and(|meta| {
                                meta.last_session_id.as_ref() == Some(&session_id)
                                    && meta.owner_tab_id.as_deref() == Some(orphan_tab_id.as_str())
                            });
                    if remove_meta {
                        state.helper_meta.lock().await.remove(&helper_id);
                    }
                    let remove_pending = state
                        .pending_session_helpers
                        .lock()
                        .await
                        .get(&helper_id)
                        .is_some_and(|owner| owner.as_deref() == Some(orphan_tab_id.as_str()));
                    if remove_pending {
                        state
                            .pending_session_helpers
                            .lock()
                            .await
                            .remove(&helper_id);
                        state.session_transaction_changed.notify_waiters();
                    }
                }
            }
        } else {
            tracing::warn!(
                target: "master_retirement",
                helper_id = ?helper_id,
                session_id = %session_id,
                "deferred tab orphan cleanup expired waiting for lifecycle gate"
            );
        };
        #[cfg(test)]
        state.deferred_retirement_cleanup_complete.notify_one();
    });
}

fn schedule_deferred_ownerless_orphan_cleanup(
    state: &Arc<MasterStateInner>,
    agent_key: AgentCmdKey,
    session_id: acp::schema::v1::SessionId,
) {
    let state = Arc::clone(state);
    tokio::task::spawn_local(async move {
        let gate = session_lifecycle_gate(&state, &session_id).await;
        let gate_result = tokio::time::timeout(SESSION_CLOSE_TIMEOUT, gate.lock()).await;
        if let Ok(_guard) = gate_result {
            let orphan_is_current = state
                .orphaned_sessions
                .lock()
                .await
                .get(&agent_key)
                .is_some_and(|sessions| sessions.contains(&session_id));
            if orphan_is_current {
                let rebound = state
                    .session_to_helper
                    .lock()
                    .await
                    .contains_key(&session_id);
                let mut orphaned_sessions = state.orphaned_sessions.lock().await;
                if let Some(sessions) = orphaned_sessions.get_mut(&agent_key) {
                    sessions.remove(&session_id);
                    if sessions.is_empty() {
                        orphaned_sessions.remove(&agent_key);
                    }
                }
                drop(orphaned_sessions);
                if !rebound {
                    retire_unbound_session_state_gate_held(&state, &session_id).await;
                }
            }
        } else {
            tracing::warn!(
                target: "master_retirement",
                session_id = %session_id,
                "deferred ownerless orphan cleanup expired waiting for lifecycle gate"
            );
        };
        #[cfg(test)]
        state.deferred_retirement_cleanup_complete.notify_one();
    });
}

fn prune_retirement_operations(
    operations: &mut HashMap<String, RetirementOperationState>,
    now: tokio::time::Instant,
) {
    operations.retain(|_, state| match state {
        RetirementOperationState::InFlight => true,
        RetirementOperationState::Completed { completed_at, .. } => {
            now.saturating_duration_since(*completed_at) < RETIREMENT_COMPLETION_TTL
        }
    });

    let mut completed = operations
        .iter()
        .filter_map(|(operation_id, state)| match state {
            RetirementOperationState::InFlight => None,
            RetirementOperationState::Completed { completed_at, .. } => {
                Some((operation_id.clone(), *completed_at))
            }
        })
        .collect::<Vec<_>>();
    if completed.len() <= RETIREMENT_COMPLETION_CAP {
        return;
    }
    let excess = completed.len() - RETIREMENT_COMPLETION_CAP;
    completed.sort_unstable_by_key(|(_, completed_at)| *completed_at);
    for (operation_id, _) in completed.into_iter().take(excess) {
        operations.remove(&operation_id);
    }
}

async fn record_retirement_completion(
    state: &MasterStateInner,
    operation_id: String,
    event: serde_json::Value,
) {
    let now = tokio::time::Instant::now();
    let mut operations = state.retirement_operations.lock().await;
    operations.insert(
        operation_id,
        RetirementOperationState::Completed {
            event,
            completed_at: now,
        },
    );
    prune_retirement_operations(&mut operations, now);
}

async fn force_cleanup_retirement_helper(
    state: &MasterStateInner,
    helper_id: HelperId,
    tab_id: &str,
    mut cleanup: ReplacedSessionCleanup,
    deadline: tokio::time::Instant,
    requires_future_disconnect: bool,
) -> ReplacedSessionCleanup {
    if let Some(late_cleanup) = state
        .closing_session_results
        .lock()
        .await
        .remove(&helper_id)
    {
        cleanup = merge_retirement_cleanup(cleanup, late_cleanup);
    }

    let mut session_ids = {
        let routes = state.session_to_helper.lock().await;
        routes
            .iter()
            .filter_map(|(session_id, route)| {
                (route.helper_id == helper_id).then_some(session_id.clone())
            })
            .collect::<HashSet<_>>()
    };
    if let Some(session_id) = state
        .helper_meta
        .lock()
        .await
        .get(&helper_id)
        .and_then(|meta| meta.last_session_id.clone())
    {
        session_ids.insert(session_id);
    }
    session_ids.extend(state.orphaned_tabs.lock().await.iter().filter_map(
        |(orphan_tab_id, (_, orphan_helper_id, session_id))| {
            (orphan_tab_id == tab_id || *orphan_helper_id == helper_id)
                .then_some(session_id.clone())
        },
    ));

    let mut session_cleanup_timed_out = false;
    for session_id in &session_ids {
        let forced = match tokio::time::timeout_at(
            deadline,
            force_retire_owned_session_state(state, helper_id, session_id),
        )
        .await
        {
            Ok(forced) => forced,
            Err(_) => {
                tracing::error!(
                    target: "master_retirement",
                    tab_id,
                    helper_id = ?helper_id,
                    session_id = %session_id,
                    "retirement deadline expired during forced session cleanup"
                );
                cleanup =
                    merge_retirement_cleanup(cleanup, ReplacedSessionCleanup::LogicalFallback);
                session_cleanup_timed_out = true;
                break;
            }
        };
        if forced == ReplacedSessionCleanup::NotOwned {
            if tokio::time::timeout_at(deadline, retire_unbound_session_state(state, session_id))
                .await
                .is_err()
            {
                tracing::error!(
                    target: "master_retirement",
                    tab_id,
                    helper_id = ?helper_id,
                    session_id = %session_id,
                    "retirement deadline expired during forced unbound-session cleanup"
                );
                cleanup =
                    merge_retirement_cleanup(cleanup, ReplacedSessionCleanup::LogicalFallback);
                session_cleanup_timed_out = true;
                break;
            }
        }
        cleanup = merge_retirement_cleanup(cleanup, forced);
    }

    if !session_cleanup_timed_out && !session_ids.is_empty() {
        let mut orphaned_sessions = state.orphaned_sessions.lock().await;
        for sessions in orphaned_sessions.values_mut() {
            for session_id in &session_ids {
                sessions.remove(session_id);
            }
        }
        orphaned_sessions.retain(|_, sessions| !sessions.is_empty());
    }
    if !session_cleanup_timed_out {
        state
            .orphaned_tabs
            .lock()
            .await
            .retain(|orphan_tab_id, (_, orphan_helper_id, _)| {
                orphan_tab_id != tab_id && *orphan_helper_id != helper_id
            });
    }

    let pending_removed = {
        let _ownership_guard = state.tab_ownership_gate.lock().await;
        let pending_removed = if session_cleanup_timed_out {
            false
        } else {
            let pending_removed = state
                .pending_session_helpers
                .lock()
                .await
                .remove(&helper_id)
                .is_some();
            state.helper_meta.lock().await.remove(&helper_id);
            state
                .unresolved_owner_retirements
                .lock()
                .await
                .remove(&helper_id);
            pending_removed
        };
        if !requires_future_disconnect && !session_cleanup_timed_out {
            state
                .closing_session_helpers
                .lock()
                .await
                .remove(&helper_id);
            state
                .destructive_session_helpers
                .lock()
                .await
                .remove(&helper_id);
            state.tab_retirement_fences.lock().await.retain(|_, fence| {
                fence.outgoing_helpers.remove(&helper_id);
                fence.phase == TabRetirementPhase::Fencing || !fence.outgoing_helpers.is_empty()
            });
        }
        pending_removed
    };
    if !session_cleanup_timed_out {
        if let Some(pending_mcp) = state.pending_session_mcp.lock().await.remove(&helper_id) {
            state.session_mcp_capabilities.cancel(&pending_mcp).await;
        }
    }
    if pending_removed {
        state.session_transaction_changed.notify_waiters();
    }
    state
        .active_retirement_helpers
        .lock()
        .await
        .remove(&helper_id);
    cleanup
}

async fn retire_captured_orphan_session(
    state: &MasterStateInner,
    helper_id: HelperId,
    tab_id: &str,
    agent_key: &AgentCmdKey,
    agent: &AgentCli,
    session_id: &acp::schema::v1::SessionId,
    deadline: tokio::time::Instant,
) -> ReplacedSessionCleanup {
    let gate = session_lifecycle_gate(state, session_id).await;
    let Ok(_guard) = tokio::time::timeout_at(deadline, gate.lock()).await else {
        return ReplacedSessionCleanup::LogicalFallback;
    };
    let orphan_is_current = state
        .orphaned_tabs
        .lock()
        .await
        .get(tab_id)
        .is_some_and(|current| current == &(agent_key.clone(), helper_id, session_id.clone()));
    if !orphan_is_current
        || state
            .session_to_helper
            .lock()
            .await
            .contains_key(session_id)
    {
        return ReplacedSessionCleanup::LogicalFallback;
    }

    let cancel = tokio::time::timeout_at(
        deadline,
        agent
            .conn
            .cancel(acp::schema::v1::CancelNotification::new(session_id.clone())),
    )
    .await;
    match cancel {
        Ok(Ok(())) => {}
        Ok(Err(error)) => {
            tracing::warn!(
                target: "master_retirement",
                tab_id,
                helper_id = ?helper_id,
                session_id = %session_id,
                agent_instance_id = %agent.instance_id,
                error = %error,
                "failed to cancel captured orphan before retirement"
            );
        }
        Err(_) => return ReplacedSessionCleanup::LogicalFallback,
    }

    let cleanup = if agent_supports_session_close(agent) {
        match tokio::time::timeout_at(
            deadline,
            agent
                .conn
                .close_session(acp::schema::v1::CloseSessionRequest::new(
                    session_id.clone(),
                )),
        )
        .await
        {
            Ok(Ok(_)) => ReplacedSessionCleanup::PhysicallyClosed,
            Ok(Err(error)) => {
                tracing::error!(
                    target: "master_retirement",
                    tab_id,
                    helper_id = ?helper_id,
                    session_id = %session_id,
                    agent_instance_id = %agent.instance_id,
                    error = %error,
                    "failed to physically close captured orphan; retiring WTA state"
                );
                ReplacedSessionCleanup::LogicalFallback
            }
            Err(_) => {
                tracing::error!(
                    target: "master_retirement",
                    tab_id,
                    helper_id = ?helper_id,
                    session_id = %session_id,
                    agent_instance_id = %agent.instance_id,
                    "timed out physically closing captured orphan; retiring WTA state"
                );
                ReplacedSessionCleanup::LogicalFallback
            }
        }
    } else {
        ReplacedSessionCleanup::LogicalFallback
    };

    {
        let mut orphaned_tabs = state.orphaned_tabs.lock().await;
        if orphaned_tabs
            .get(tab_id)
            .is_some_and(|current| current == &(agent_key.clone(), helper_id, session_id.clone()))
        {
            orphaned_tabs.remove(tab_id);
        }
    }
    {
        let mut orphaned_sessions = state.orphaned_sessions.lock().await;
        if let Some(sessions) = orphaned_sessions.get_mut(agent_key) {
            sessions.remove(session_id);
            if sessions.is_empty() {
                orphaned_sessions.remove(agent_key);
            }
        }
    }
    retire_unbound_session_state_gate_held(state, session_id).await;
    cleanup
}

async fn retire_ownerless_orphan_session(
    state: &Arc<MasterStateInner>,
    agent_key: &AgentCmdKey,
    session_id: &acp::schema::v1::SessionId,
    deadline: tokio::time::Instant,
) -> ReplacedSessionCleanup {
    let gate = session_lifecycle_gate(state, session_id).await;
    let Ok(_guard) = tokio::time::timeout_at(deadline, gate.lock()).await else {
        tracing::error!(
            target: "master_retirement",
            session_id = %session_id,
            "retirement deadline expired waiting for ownerless orphan lifecycle gate; deferring exact orphan cleanup"
        );
        schedule_deferred_ownerless_orphan_cleanup(state, agent_key.clone(), session_id.clone());
        return ReplacedSessionCleanup::LogicalFallback;
    };

    let orphan_is_current = state
        .orphaned_sessions
        .lock()
        .await
        .get(agent_key)
        .is_some_and(|sessions| sessions.contains(session_id));
    if !orphan_is_current {
        return ReplacedSessionCleanup::NotOwned;
    }
    if state
        .session_to_helper
        .lock()
        .await
        .contains_key(session_id)
    {
        let mut orphaned_sessions = state.orphaned_sessions.lock().await;
        if let Some(sessions) = orphaned_sessions.get_mut(agent_key) {
            sessions.remove(session_id);
            if sessions.is_empty() {
                orphaned_sessions.remove(agent_key);
            }
        }
        return ReplacedSessionCleanup::NotOwned;
    }

    let agent = {
        let agents = state.agents.lock().await;
        agents.get(agent_key).and_then(|cell| cell.get()).cloned()
    };
    let cleanup = if let Some(agent) = agent {
        let cancel_timed_out = match tokio::time::timeout_at(
            deadline,
            agent
                .conn
                .cancel(acp::schema::v1::CancelNotification::new(session_id.clone())),
        )
        .await
        {
            Ok(Ok(())) => false,
            Ok(Err(error)) => {
                tracing::warn!(
                    target: "master_retirement",
                    session_id = %session_id,
                    agent_instance_id = %agent.instance_id,
                    error = %error,
                    "failed to cancel ownerless orphan before retirement"
                );
                false
            }
            Err(_) => {
                tracing::error!(
                    target: "master_retirement",
                    session_id = %session_id,
                    agent_instance_id = %agent.instance_id,
                    "timed out cancelling ownerless orphan; retiring WTA state"
                );
                true
            }
        };
        if cancel_timed_out || !agent_supports_session_close(&agent) {
            ReplacedSessionCleanup::LogicalFallback
        } else {
            match tokio::time::timeout_at(
                deadline,
                agent
                    .conn
                    .close_session(acp::schema::v1::CloseSessionRequest::new(
                        session_id.clone(),
                    )),
            )
            .await
            {
                Ok(Ok(_)) => ReplacedSessionCleanup::PhysicallyClosed,
                Ok(Err(error)) => {
                    tracing::error!(
                        target: "master_retirement",
                        session_id = %session_id,
                        agent_instance_id = %agent.instance_id,
                        error = %error,
                        "failed to physically close ownerless orphan; retiring WTA state"
                    );
                    ReplacedSessionCleanup::LogicalFallback
                }
                Err(_) => {
                    tracing::error!(
                        target: "master_retirement",
                        session_id = %session_id,
                        agent_instance_id = %agent.instance_id,
                        "timed out physically closing ownerless orphan; retiring WTA state"
                    );
                    ReplacedSessionCleanup::LogicalFallback
                }
            }
        }
    } else {
        tracing::warn!(
            target: "master_retirement",
            session_id = %session_id,
            "ownerless orphan agent is unavailable; retiring WTA state"
        );
        ReplacedSessionCleanup::LogicalFallback
    };

    {
        let mut orphaned_sessions = state.orphaned_sessions.lock().await;
        if let Some(sessions) = orphaned_sessions.get_mut(agent_key) {
            sessions.remove(session_id);
            if sessions.is_empty() {
                orphaned_sessions.remove(agent_key);
            }
        }
    }
    retire_unbound_session_state_gate_held(state, session_id).await;
    cleanup
}

async fn retire_helper_transaction(
    state: &MasterStateInner,
    captured: CapturedHelperRetirement,
    deadline: tokio::time::Instant,
) -> (HelperId, Option<String>, ReplacedSessionCleanup) {
    let CapturedHelperRetirement {
        helper_id,
        owner_tab_id,
        sessions,
        logical_fallback_required,
    } = captured;
    let results = futures::future::join_all(sessions.into_iter().map(|session| async move {
        let CapturedRetirementSession {
            session_id,
            agent,
            source,
        } = session;
        let route = match source {
            CapturedRetirementSessionSource::Route(route) => route,
            CapturedRetirementSessionSource::Orphan { tab_id, agent_key } => {
                return retire_captured_orphan_session(
                    state,
                    helper_id,
                    &tab_id,
                    &agent_key,
                    &agent,
                    &session_id,
                    deadline,
                )
                .await;
            }
        };
        let gate = session_lifecycle_gate(state, &session_id).await;
        let restored = match tokio::time::timeout_at(deadline, gate.lock()).await {
            Ok(_guard) => {
                let mut routes = state.session_to_helper.lock().await;
                match routes.get_for_instance(&session_id, agent.instance_id) {
                    Some(route) if route.helper_id == helper_id => true,
                    Some(_) => false,
                    None => {
                        routes.insert(session_id.clone(), route);
                        true
                    }
                }
            }
            Err(_) => false,
        };
        if !restored {
            return ReplacedSessionCleanup::LogicalFallback;
        }
        close_and_retire_owned_session(state, helper_id, &agent, &session_id, deadline, true)
            .await
            .map(|cleanup| {
                if cleanup == ReplacedSessionCleanup::NotOwned {
                    ReplacedSessionCleanup::LogicalFallback
                } else {
                    cleanup
                }
            })
            .unwrap_or(ReplacedSessionCleanup::LogicalFallback)
    }))
    .await;
    let initial_cleanup = if logical_fallback_required {
        ReplacedSessionCleanup::LogicalFallback
    } else {
        ReplacedSessionCleanup::NotOwned
    };
    let mut cleanup = results
        .into_iter()
        .fold(initial_cleanup, merge_retirement_cleanup);

    loop {
        let notified = state.session_transaction_changed.notified();
        if !state
            .pending_session_helpers
            .lock()
            .await
            .contains_key(&helper_id)
        {
            break;
        }
        if tokio::time::timeout_at(deadline, notified).await.is_err() {
            tracing::error!(
                target: "master_retirement",
                helper_id = ?helper_id,
                "timed out waiting for captured helper session transaction retirement"
            );
            cleanup = merge_retirement_cleanup(cleanup, ReplacedSessionCleanup::LogicalFallback);
            break;
        }
    }

    cleanup = force_cleanup_retirement_helper(state, helper_id, "", cleanup, deadline, true).await;
    (helper_id, owner_tab_id, cleanup)
}

async fn retire_tab_transaction(
    state: &Arc<MasterStateInner>,
    tab_id: String,
    deadline: tokio::time::Instant,
) -> ReplacedSessionCleanup {
    // Establish the destructive fence before resolving ownership. This makes
    // a concurrent owner publication serialize either wholly before the fence
    // (and become the bound outgoing helper) or wholly after it (and fail).
    let retirement_target = begin_tab_retirement(state, &tab_id).await;
    let current_tab_id = current_tab_retirement_id(state, &tab_id).await;

    let mut cleanup = match retire_tab_session(
        state,
        &crate::session_registry::CloseTabSessionParams {
            tab_id: current_tab_id,
        },
        false,
        true,
        deadline,
    )
    .await
    {
        Ok(cleanup) => cleanup,
        Err(error) => {
            tracing::error!(
                target: "master_retirement",
                tab_id,
                error = %error,
                "destructive tab retirement failed; forcing logical cleanup"
            );
            ReplacedSessionCleanup::LogicalFallback
        }
    };
    if let Some(retirement_target) = retirement_target {
        let helper_id = retirement_target.helper_id;
        loop {
            let notified = state.session_transaction_changed.notified();
            if !state
                .pending_session_helpers
                .lock()
                .await
                .contains_key(&helper_id)
            {
                break;
            }
            if tokio::time::timeout_at(deadline, notified).await.is_err() {
                tracing::error!(
                    target: "master_retirement",
                    tab_id,
                    helper_id = ?helper_id,
                    "timed out waiting for pending session transaction retirement"
                );
                cleanup =
                    merge_retirement_cleanup(cleanup, ReplacedSessionCleanup::LogicalFallback);
                break;
            }
        }
        let current_tab_id = current_tab_retirement_id(state, &tab_id).await;
        cleanup = force_cleanup_retirement_helper(
            state,
            helper_id,
            &current_tab_id,
            cleanup,
            deadline,
            retirement_target.requires_future_disconnect,
        )
        .await;
    }
    complete_tab_retirement(state, &tab_id).await;
    cleanup
}

async fn run_retirement_operation(
    state: Arc<MasterStateInner>,
    operation_id: String,
    scope: String,
    requested_tabs: Vec<String>,
    reason: String,
) {
    if scope == "all" {
        let targets = begin_all_retirement(&state).await;
        let deadline = tokio::time::Instant::now() + retirement_pending_timeout(&state);
        let mut processed_helpers = HashSet::new();
        let orphaned_tabs = targets.orphaned_tabs;
        let ownerless_orphans = targets.ownerless_orphans;
        let helper_results = futures::future::join_all(
            targets
                .helpers
                .into_iter()
                .map(|captured| retire_helper_transaction(&state, captured, deadline)),
        );
        let orphan_results = futures::future::join_all(
            orphaned_tabs
                .iter()
                .cloned()
                .map(|tab_id| retire_tab_transaction(&state, tab_id, deadline)),
        );
        let ownerless_results =
            futures::future::join_all(ownerless_orphans.iter().map(|(agent_key, session_id)| {
                retire_ownerless_orphan_session(&state, agent_key, session_id, deadline)
            }));
        let (helper_results, orphan_results, ownerless_results) =
            tokio::join!(helper_results, orphan_results, ownerless_results);
        let mut failed_tabs = Vec::new();
        let mut unattributed_failures = Vec::new();
        for (helper_id, owner_tab_id, cleanup) in helper_results {
            processed_helpers.insert(helper_id);
            if cleanup == ReplacedSessionCleanup::LogicalFallback {
                if let Some(tab_id) = owner_tab_id {
                    failed_tabs.push(tab_id);
                } else {
                    unattributed_failures.push(format!("{helper_id:?}"));
                }
            }
        }
        unattributed_failures.extend(ownerless_orphans.iter().zip(ownerless_results).filter_map(
            |((_, session_id), cleanup)| {
                (cleanup == ReplacedSessionCleanup::LogicalFallback)
                    .then(|| format!("orphan:{session_id}"))
            },
        ));
        while let Some(next_batch) = finish_all_retirement_batch(&state, &processed_helpers).await {
            let (captured, captured_orphaned_tabs) =
                capture_helper_retirements(&state, &next_batch).await;
            let orphaned_tabs = state
                .orphaned_tabs
                .lock()
                .await
                .iter()
                .filter_map(|(tab_id, (_, helper_id, _))| {
                    (next_batch.contains(helper_id) && !captured_orphaned_tabs.contains(tab_id))
                        .then_some(tab_id.clone())
                })
                .collect::<Vec<_>>();
            let helper_results = futures::future::join_all(
                captured
                    .into_iter()
                    .map(|captured| retire_helper_transaction(&state, captured, deadline)),
            );
            let orphan_results = futures::future::join_all(
                orphaned_tabs
                    .iter()
                    .cloned()
                    .map(|tab_id| retire_tab_transaction(&state, tab_id, deadline)),
            );
            let (helper_results, orphan_results) = tokio::join!(helper_results, orphan_results);
            for (helper_id, owner_tab_id, cleanup) in helper_results {
                processed_helpers.insert(helper_id);
                if cleanup == ReplacedSessionCleanup::LogicalFallback {
                    if let Some(tab_id) = owner_tab_id {
                        failed_tabs.push(tab_id);
                    } else {
                        unattributed_failures.push(format!("{helper_id:?}"));
                    }
                }
            }
            failed_tabs.extend(orphaned_tabs.into_iter().zip(orphan_results).filter_map(
                |(tab_id, cleanup)| {
                    (cleanup == ReplacedSessionCleanup::LogicalFallback).then_some(tab_id)
                },
            ));
        }
        failed_tabs.extend(orphaned_tabs.into_iter().zip(orphan_results).filter_map(
            |(tab_id, cleanup)| {
                (cleanup == ReplacedSessionCleanup::LogicalFallback).then_some(tab_id)
            },
        ));
        failed_tabs.sort();
        failed_tabs.dedup();
        unattributed_failures.sort();
        unattributed_failures.dedup();
        let event = build_agent_sessions_retired_event(
            &operation_id,
            &reason,
            &failed_tabs,
            &unattributed_failures,
        );
        record_retirement_completion(&state, operation_id, event.clone()).await;
        publish_agent_sessions_retired(&state, event);
        return;
    }

    let targets: Vec<String> = if scope == "tabs" {
        requested_tabs
            .into_iter()
            .filter(|tab_id| !tab_id.is_empty())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    } else {
        let event =
            build_agent_sessions_retired_event(&operation_id, &reason, &requested_tabs, &[]);
        record_retirement_completion(&state, operation_id, event.clone()).await;
        publish_agent_sessions_retired(&state, event);
        return;
    };

    let deadline = tokio::time::Instant::now() + retirement_pending_timeout(&state);
    let results = futures::future::join_all(
        targets
            .iter()
            .cloned()
            .map(|tab_id| retire_tab_transaction(&state, tab_id, deadline)),
    )
    .await;
    let failed_tabs = targets
        .into_iter()
        .zip(results)
        .filter_map(|(tab_id, cleanup)| {
            (cleanup == ReplacedSessionCleanup::LogicalFallback).then_some(tab_id)
        })
        .collect::<Vec<_>>();
    let event = build_agent_sessions_retired_event(&operation_id, &reason, &failed_tabs, &[]);
    record_retirement_completion(&state, operation_id, event.clone()).await;
    publish_agent_sessions_retired(&state, event);
}

async fn handle_retire_agent_sessions_event(
    state: &Arc<MasterStateInner>,
    params: serde_json::Value,
) {
    let operation_id = params
        .get("operation_id")
        .and_then(|value| value.as_str())
        .unwrap_or("")
        .to_string();
    if operation_id.is_empty() {
        tracing::warn!(
            target: "master_retirement",
            "retire_agent_sessions missing nonempty operation_id"
        );
        return;
    }
    let scope = params
        .get("scope")
        .and_then(|value| value.as_str())
        .unwrap_or("")
        .to_string();
    let reason = params
        .get("reason")
        .and_then(|value| value.as_str())
        .unwrap_or("")
        .to_string();
    let tab_ids = params
        .get("tab_ids")
        .and_then(|value| value.as_array())
        .map(|values| {
            values
                .iter()
                .filter_map(|value| value.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();

    let replay = {
        let mut operations = state.retirement_operations.lock().await;
        prune_retirement_operations(&mut operations, tokio::time::Instant::now());
        match operations.get(&operation_id) {
            Some(RetirementOperationState::InFlight) => return,
            Some(RetirementOperationState::Completed { event, .. }) => Some(event.clone()),
            None => {
                operations.insert(operation_id.clone(), RetirementOperationState::InFlight);
                None
            }
        }
    };
    if let Some(event) = replay {
        publish_agent_sessions_retired(state, event);
        return;
    }

    let operation_state = Arc::clone(state);
    tokio::task::spawn_local(async move {
        run_retirement_operation(operation_state, operation_id, scope, tab_ids, reason).await;
    });
}

async fn validate_master_hook_source(
    state: &MasterStateInner,
    params: &serde_json::Value,
    key: &str,
    pane_id: &str,
    cli_source: &crate::agent_sessions::CliSource,
) -> Result<Option<crate::agent_sessions::SessionLocation>, &'static str> {
    use crate::agent_sessions::{pane_key, AgentStatus, CliSource, SessionLocation, SessionOrigin};

    let distro = params
        .get("wsl_distro")
        .map(|value| {
            value
                .as_str()
                .filter(|distro| crate::agent_source::is_safe_wsl_distro_name(distro))
                .ok_or("invalid WSL distro metadata")
        })
        .transpose()?;
    let pane = pane_key(pane_id);
    let provider_id = cli_source.canonical_provider_id();
    let mut known_location = None;
    let indexed_owner = state.registry.lookup_active_by_pane(pane_id).await;
    for row in state.registry.snapshot().await {
        let same_session = row.session_id.0.as_ref() == key;
        let same_pane =
            row.pane_session_id.as_deref().map(pane_key).as_deref() == Some(pane.as_str());
        // CLI hooks and ACP conversations are different Antigravity universes,
        // even when a different pane owns the same raw SDK ID.
        if same_session
            && matches!(cli_source, CliSource::Antigravity)
            && row.origin == Some(SessionOrigin::AgentPane)
        {
            return Err("Antigravity CLI hook raw session ID conflicts with an ACP conversation");
        }
        // Only a qualified, indexed owner can disambiguate another pane's row.
        // Conflicting claims to this same pane remain an admission failure.
        if same_session
            && !same_pane
            && indexed_owner.as_ref().is_some_and(|owner| {
                owner.session_id.0.as_ref() == key
                    && owner.cli_source.as_ref() == Some(cli_source)
                    && owner.history_row_key().is_some()
                    && owner.session_universe.is_none()
                    && crate::session_registry::SessionIdentity::from_info(owner)
                        != crate::session_registry::SessionIdentity::from_info(&row)
            })
        {
            continue;
        }
        let same_provider = match row
            .provider_id
            .as_deref()
            .map(str::trim)
            .filter(|id| !id.is_empty())
        {
            Some(id) => provider_id
                .as_deref()
                .is_some_and(|incoming| id.eq_ignore_ascii_case(incoming)),
            None => row.cli_source.as_ref() == Some(cli_source),
        };
        if same_session && !same_provider {
            return Err("agent hook raw session ID conflicts with another provider");
        }
        let Some(distro) = distro else {
            continue;
        };
        let live = matches!(
            row.status,
            Some(
                AgentStatus::Idle
                    | AgentStatus::Working
                    | AgentStatus::Attention
                    | AgentStatus::Error
            )
        );
        if same_session && live && !pane.is_empty() && row.pane_session_id.is_some() && !same_pane {
            return Err("WSL hook does not match the session's owning pane");
        }
        if !same_session && !(live && !pane.is_empty() && same_pane) {
            continue;
        }
        match &row.location {
            SessionLocation::Host => return Err("WSL hook contradicts known host source"),
            SessionLocation::Wsl { distro: known } => {
                if !known.eq_ignore_ascii_case(distro) {
                    return Err("WSL hook contradicts known distro");
                }
                known_location = Some(row.location.clone());
            }
            SessionLocation::Unknown => {}
        }
    }
    if let Some(location) = known_location {
        return Ok(Some(location));
    }
    let Some(distro) = distro else {
        return Ok(None);
    };

    // Reuse registry provenance on subsequent hooks. For a new source, request
    // metadata only, never terminal output or a WSL process. Missing interactive
    // shell metadata is normal for forwarded hooks and is not evidence of Host.
    if let Some(wt) = state.wt.as_ref().filter(|wt| wt.is_available()) {
        if !pane.is_empty() {
            match tokio::time::timeout(
                std::time::Duration::from_millis(250),
                wt.request(
                    "get_pane_context",
                    serde_json::json!({
                        "session_id": pane_id,
                        "max_lines": 0,
                        "max_chars": 0,
                    }),
                ),
            )
            .await
            {
                Ok(Ok(context)) => {
                    let context_pane = context.get("pane");
                    if let Some(owner) = context_pane
                        .and_then(|pane| pane.get("session_id"))
                        .and_then(serde_json::Value::as_str)
                    {
                        if pane_key(owner) != pane {
                            return Err("WSL hook context belongs to another pane");
                        }
                    }
                    if let Some(shell) = context_pane
                        .and_then(|pane| pane.get("shell"))
                        .and_then(serde_json::Value::as_str)
                        .filter(|shell| !shell.is_empty())
                    {
                        if !shell
                            .strip_prefix("wsl:")
                            .is_some_and(|known| known.eq_ignore_ascii_case(distro))
                        {
                            return Err("WSL hook contradicts owning pane source");
                        }
                    }
                }
                Ok(Err(_)) | Err(_) => {
                    tracing::debug!(
                        target: "master_wt_event",
                        "hook pane source unavailable; retaining validated WSL metadata"
                    );
                }
            }
        }
    }
    Ok(Some(SessionLocation::Wsl {
        distro: distro.to_string(),
    }))
}

/// Route one COM `agent_event` hook into master's authoritative registry.
///
/// Master subscribes to the COM broadcast directly, so this runs once per hook
/// invocation no matter how many helpers are alive. The event taxonomy is
/// shared with the helper's pane-local routing through
/// [`crate::app::plan_agent_event`], so the two can never disagree about what a
/// hook means.
async fn handle_master_agent_event(state: &Arc<MasterStateInner>, params: &serde_json::Value) {
    handle_master_agent_event_with_probe(
        state,
        params,
        crate::session_watcher::copilot_status::owned_by_process,
    )
    .await;
}

async fn recover_copilot_prompt<F, Fut>(
    state: &MasterStateInner,
    row: crate::session_registry::SessionInfo,
    pane_id: &str,
    payload: &serde_json::Value,
    probe: F,
) -> bool
where
    F: FnOnce(crate::session_registry::SessionInfo, u32) -> Fut,
    Fut: std::future::Future<
        Output = Result<bool, crate::session_watcher::copilot_status::ProbeError>,
    >,
{
    if !row.can_recover_copilot_prompt() || uuid::Uuid::parse_str(pane_id).is_err() {
        return false;
    }
    let Some(cwd) = payload
        .get("cwd")
        .and_then(serde_json::Value::as_str)
        .filter(|cwd| !cwd.trim().is_empty())
    else {
        return false;
    };
    let Some(wt) = state.wt.as_ref().filter(|wt| wt.is_available()) else {
        return false;
    };
    let context = match tokio::time::timeout(
        std::time::Duration::from_secs(2),
        wt.request(
            "get_pane_context",
            serde_json::json!({ "session_id": pane_id, "max_lines": 0, "max_chars": 0 }),
        ),
    )
    .await
    {
        Ok(Ok(context)) => context,
        Ok(Err(error)) => {
            tracing::debug!(target: "master_wt_event", %error, "prompt recovery pane context unavailable");
            return false;
        }
        Err(_) => {
            tracing::debug!(target: "master_wt_event", "prompt recovery pane context timed out");
            return false;
        }
    };
    let pane = &context["pane"];
    if pane["session_id"]
        .as_str()
        .map(crate::agent_sessions::pane_key)
        .as_deref()
        != Some(crate::agent_sessions::pane_key(pane_id).as_str())
        || pane["native_agent_provider_id"].as_str() != Some("copilot")
        || pane["is_agent_pane"].as_bool() != Some(false)
    {
        return false;
    }
    let Some(pid) = pane["pid"]
        .as_u64()
        .and_then(|pid| u32::try_from(pid).ok())
        .filter(|pid| *pid != 0)
    else {
        return false;
    };
    match probe(row.clone(), pid).await {
        Ok(true) => {}
        Ok(false) => return false,
        Err(error) => {
            tracing::debug!(target: "master_wt_event", ?error, "prompt recovery lease unavailable");
            return false;
        }
    }
    let identity = crate::session_registry::SessionIdentity::from_info(&row);
    let gate = session_lifecycle_gate(state, &identity.session_id).await;
    let _guard = gate.lock().await;
    if !state
        .registry
        .recover_copilot_prompt(&row, pane_id, std::path::PathBuf::from(cwd))
        .await
    {
        return false;
    }
    state.hook_owned.lock().await.insert(identity);
    state.born_bound.lock().await.remove(&row.session_id);
    tracing::info!(
        target: "master_wt_event",
        session_key = %row.session_id,
        pane_id,
        "recovered missing Copilot session-start from verified root prompt"
    );
    true
}

async fn handle_master_agent_event_with_probe<F, Fut>(
    state: &Arc<MasterStateInner>,
    params: &serde_json::Value,
    probe: F,
) where
    F: FnOnce(crate::session_registry::SessionInfo, u32) -> Fut,
    Fut: std::future::Future<
        Output = Result<bool, crate::session_watcher::copilot_status::ProbeError>,
    >,
{
    use crate::agent_sessions::{CliSource, SessionEvent, SessionLocation};
    use crate::session_registry::SessionIdentity;

    let event = params.get("event").and_then(|v| v.as_str()).unwrap_or("");
    if !event.starts_with("agent.") {
        return;
    }
    let cli_source = CliSource::parse(params.get("cli_source").and_then(|v| v.as_str()));
    let asid = params
        .get("agent_session_id")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    // Copilot Memory runs internal sidekick workers in the parent CLI process.
    // Their hooks inherit the parent's WT pane but carry a distinct
    // `sidekick-*` session id; treating those as user sessions would rebind the
    // pane away from its real owner.
    if cli_source == CliSource::Copilot && asid.starts_with("sidekick-") {
        return;
    }
    let pane_id = params
        .get("pane_id")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .or_else(|| params.get("session_id").and_then(|v| v.as_str()))
        .unwrap_or("");

    let Some((key, session_known)) =
        resolve_master_hook_key(state, asid, pane_id, &cli_source, event).await
    else {
        // No real ACP session id and no live row to attach to. The helper keeps
        // a `pane:<guid>` placeholder for its own bookkeeping, but master only
        // ever tracks real sessions — a synthetic key here would surface as a
        // duplicate row shadowing the real one.
        tracing::debug!(
            target: "master_wt_event",
            event,
            pane_id,
            cli_source = ?cli_source,
            "agent_event has no resolvable session; not tracked by master"
        );
        return;
    };

    let payload = params
        .get("payload")
        .cloned()
        .unwrap_or(serde_json::Value::Null);
    let rows = state.registry.snapshot().await;
    let non_binding_opencode = cli_source == CliSource::OpenCode
        && payload
            .get("pane_owner")
            .and_then(serde_json::Value::as_bool)
            == Some(false);
    let owner_pane = if non_binding_opencode {
        if asid.is_empty()
            || !matches!(
                event,
                "agent.prompt.submit"
                    | "agent.tool.starting"
                    | "agent.stop"
                    | "agent.notification"
                    | "agent.error"
                    | "agent.session.renamed"
                    | "agent.cwd.changed"
                    | "agent.session.end"
            )
        {
            return;
        }
        let mut matches = rows.iter().filter(|row| row.session_id.0.as_ref() == key);
        let Some(row) = matches.next() else {
            tracing::debug!(target: "master_wt_event", key, event, "ignored unknown OpenCode server activity");
            return;
        };
        if matches.next().is_some()
            || row.cli_source.as_ref() != Some(&cli_source)
            || !matches!(
                row.status,
                Some(
                    crate::agent_sessions::AgentStatus::Idle
                        | crate::agent_sessions::AgentStatus::Working
                        | crate::agent_sessions::AgentStatus::Attention
                        | crate::agent_sessions::AgentStatus::Error
                )
            )
        {
            return;
        }
        match row
            .pane_session_id
            .as_deref()
            .filter(|pane| !pane.is_empty())
        {
            Some(pane) => pane.to_string(),
            None if event == "agent.session.end"
                && state
                    .hook_owned
                    .lock()
                    .await
                    .contains(&crate::session_registry::SessionIdentity::from_info(&row)) =>
            {
                String::new()
            }
            None => return,
        }
    } else {
        pane_id.to_string()
    };
    let location =
        match validate_master_hook_source(state, params, &key, &owner_pane, &cli_source).await {
            Ok(location) => location,
            Err(reason) => {
                tracing::warn!(target: "master_wt_event", reason, "rejected agent hook source");
                return;
            }
        };

    let pane_key = crate::agent_sessions::pane_key(&owner_pane);
    let owner = state.registry.lookup_active_by_pane(&owner_pane).await;
    let mut candidates = rows.iter().filter(|row| row.session_id.0.as_ref() == key);
    let unique_row = candidates.next().filter(|_| candidates.next().is_none());
    if !non_binding_opencode
        && crate::app::opencode_end_from_another_pane(
            &cli_source,
            event,
            owner
                .as_ref()
                .filter(|row| row.session_id.0.as_ref() == key)
                .or(unique_row)
                .filter(|row| row.cli_source.as_ref() == Some(&cli_source))
                .and_then(|row| row.pane_session_id.as_deref()),
            pane_id,
        )
    {
        tracing::debug!(target: "master_wt_event", key, pane_id, "ignored stale OpenCode end from another pane");
        return;
    }
    if cli_source == CliSource::OpenCode
        && event == "agent.session.end"
        && !non_binding_opencode
        && !rows.iter().any(|row| {
            row.session_id.0.as_ref() == key
                && row.cli_source.as_ref() == Some(&cli_source)
                && row.pane_session_id.as_deref().is_some_and(|pane| {
                    !pane_id.is_empty()
                        && crate::agent_sessions::pane_key(pane)
                            == crate::agent_sessions::pane_key(pane_id)
                })
        })
    {
        return;
    }
    let pane_owned_by_other = owner.as_ref().is_some_and(|row| {
        row.session_id.0.as_ref() != key || row.cli_source.as_ref() != Some(&cli_source)
    });
    if owner.as_ref().is_some_and(|row| {
        row.session_id.0.as_ref() == key
            && (row.cli_source.as_ref() != Some(&cli_source)
                || location
                    .as_ref()
                    .is_some_and(|location| &row.location != location))
    }) {
        return;
    }
    let qualified_owner = owner.as_ref().filter(|row| {
        row.session_id.0.as_ref() == key
            && row.cli_source.as_ref() == Some(&cli_source)
            && row.session_universe.is_none()
            && location
                .as_ref()
                .is_none_or(|location| &row.location == location)
    });
    let mut hook_identity = qualified_owner.map(SessionIdentity::from_info);
    let known_row = qualified_owner.or(unique_row.filter(|row| {
        row.cli_source.as_ref() == Some(&cli_source) && row.session_universe.is_none()
    }));
    if hook_identity.is_none()
        && rows
            .iter()
            .filter(|row| row.session_id.0.as_ref() == key)
            .take(2)
            .count()
            > 1
        && !matches!(event, "agent.session.started" | "agent.session.start")
    {
        return;
    }
    let facts = crate::app::AgentEventFacts {
        session_status: known_row.and_then(|row| row.status.clone()),
        key,
        session_known: session_known || non_binding_opencode || qualified_owner.is_some(),
        pane_owned_by_other,
    };
    let session_key = facts.key.clone();
    let sid = acp::schema::v1::SessionId::new(session_key.clone());
    let location = location
        .or_else(|| qualified_owner.map(|row| row.location.clone()))
        .filter(SessionLocation::is_actionable)
        .unwrap_or(SessionLocation::Host);
    let plan = crate::app::plan_agent_event(event, &payload, &owner_pane, &cli_source, &facts);
    if plan.events.is_empty() {
        return;
    }
    let mut changed = false;
    if event == "agent.prompt.submit"
        && cli_source == CliSource::Copilot
        && session_known
        && !pane_owned_by_other
    {
        if let Some(row) = known_row {
            changed =
                recover_copilot_prompt(state, row.clone(), &owner_pane, &payload, probe).await;
            if changed {
                hook_identity = Some(SessionIdentity::from_info(row));
            }
        }
    }
    // The shared planner still emits ConnectionFailed for the legacy local
    // consumer. COM provider errors are activity, not transport failures.
    let activity_only = !changed
        && plan.events.iter().all(|ev| {
            session_event_is_activity_only(ev)
                || (event == "agent.error" && matches!(ev, SessionEvent::ConnectionFailed { .. }))
        });

    let mut refresh_keys = HashSet::new();
    let transition_count = plan.events.len();
    for ev in plan.events {
        let ev = if cli_source == CliSource::OpenCode && event == "agent.session.end" {
            match ev {
                SessionEvent::SessionStopped { key, reason } => {
                    SessionEvent::SessionStoppedIfOwner {
                        key,
                        pane_session_id: (!owner_pane.is_empty()).then(|| pane_key.clone()),
                        reason,
                    }
                }
                other => other,
            }
        } else {
            ev
        };
        tracing::debug!(
            target: "master_wt_event",
            event = ?ev,
            "received COM agent hook"
        );
        if let SessionEvent::ConnectionFailed { reason, .. } = &ev {
            if event == "agent.error" {
                if let Some(identity) = hook_identity.as_ref() {
                    let gate = session_lifecycle_gate(state, &identity.session_id).await;
                    let _guard = gate.lock().await;
                    changed |= state
                        .registry
                        .apply_provider_error(Some(identity), &pane_key, reason)
                        .await;
                }
                continue;
            }
        }
        if let Some(identity) = hook_identity.as_ref() {
            if matches!(
                &ev,
                SessionEvent::SessionStopped { .. }
                    | SessionEvent::SessionStoppedIfOwner { .. }
                    | SessionEvent::SessionUnbound { .. }
                    | SessionEvent::SessionRenamed { .. }
            ) {
                let gate = session_lifecycle_gate(state, &identity.session_id).await;
                let _guard = gate.lock().await;
                let applied = state
                    .registry
                    .apply_exact_hook_lifecycle(identity, &pane_key, ev)
                    .await;
                if applied {
                    state.hook_owned.lock().await.insert(identity.clone());
                    state.born_bound.lock().await.remove(&sid);
                }
                changed |= applied;
                continue;
            }
        }
        let is_start = matches!(&ev, SessionEvent::SessionStarted { .. });
        let ev = match hook_identity.as_ref() {
            Some(identity) if identity.history_key.is_some() => {
                ev.qualify_hook(identity.clone(), &pane_key)
            }
            _ => ev,
        };
        let (applied, refresh_key) =
            apply_master_session_event(state, ev, false, location.clone()).await;
        changed |= applied;
        if let Some(key) = refresh_key {
            refresh_keys.insert(key);
        }
        if is_start {
            if !applied {
                break;
            }
            hook_identity = state
                .registry
                .lookup_active_by_pane(&pane_key)
                .await
                .filter(|row| {
                    row.session_id == sid
                        && row.cli_source.as_ref() == Some(&cli_source)
                        && row.location == location
                        && row.session_universe.is_none()
                })
                .as_ref()
                .map(SessionIdentity::from_info);
            if hook_identity.is_none() && !pane_key.is_empty() {
                // A born-bound or helper-owned pane can reject the binding
                // even though the start recorded metadata for the session.
                break;
            }
        }
    }
    let final_row = match hook_identity {
        Some(identity) => state.registry.lookup_identity(&identity).await,
        None => state.registry.lookup(&sid).await,
    };
    let final_status = final_row.as_ref().and_then(|row| row.status.clone());
    tracing::info!(
        target: "master_wt_event",
        hook_event = event,
        session_key,
        transition_count,
        changed,
        final_status = ?final_status,
        "processed COM agent hook"
    );
    if changed {
        broadcast_session_status_change(
            state,
            Some(session_key.as_str()).filter(|_| activity_only),
        )
        .await;
    }

    // Title lookup can wait on the agent's ACP `session/list` timeout. Never
    // hold the sole COM event consumer behind it: all reducer transitions above
    // are already visible, and an eventual title upgrade gets its own push.
    for key in refresh_keys {
        let state = Arc::clone(state);
        tokio::spawn(async move {
            let sid = acp::schema::v1::SessionId::new(key);
            try_refresh_title_via_acp(&state, &sid).await;
        });
    }
}

/// Resolve `(key, session_known)` for an inbound hook against master's
/// snapshot, mirroring the helper's key resolution minus the `pane:<guid>`
/// placeholder master never stores. `None` means "not a session master tracks".
async fn resolve_master_hook_key(
    state: &Arc<MasterStateInner>,
    asid: &str,
    pane_session_id: &str,
    cli_source: &crate::agent_sessions::CliSource,
    event: &str,
) -> Option<(String, bool)> {
    use crate::agent_sessions::{AgentStatus, CliSource};

    let snapshot = state.registry.snapshot().await;
    let is_live = |s: &crate::session_registry::SessionInfo| {
        matches!(
            s.status,
            Some(AgentStatus::Idle)
                | Some(AgentStatus::Working)
                | Some(AgentStatus::Attention)
                | Some(AgentStatus::Error)
        )
    };

    if !asid.is_empty() {
        if let Some(owner) = state.registry.lookup_active_by_pane(pane_session_id).await {
            if owner.session_id.0.as_ref() == asid
                && owner.cli_source.as_ref() == Some(cli_source)
                && owner.session_universe.is_none()
            {
                return Some((asid.to_string(), true));
            }
        }
        let candidates: Vec<_> = snapshot
            .iter()
            .filter(|row| row.session_id.0.as_ref() == asid)
            .collect();
        // Raw IDs alone are not canonical identity. Without a unique provider
        // and source-qualified row, activity must not borrow another row's birth.
        let known = candidates.len() == 1
            && candidates[0].cli_source.as_ref() == Some(cli_source)
            && candidates[0].session_universe.is_none()
            && (candidates[0].location == crate::agent_sessions::SessionLocation::Host
                || candidates[0]
                    .pane_session_id
                    .as_deref()
                    .is_some_and(|pane| {
                        !pane_session_id.is_empty()
                            && crate::agent_sessions::pane_key(pane)
                                == crate::agent_sessions::pane_key(pane_session_id)
                    }));
        return Some((asid.to_string(), known));
    }

    // No id in the payload. Prefer the session currently bound to the pane the
    // hook came from.
    let pane_lc = crate::agent_sessions::pane_key(pane_session_id);
    if !pane_lc.is_empty() {
        if let Some(row) = snapshot.iter().find(|s| {
            s.pane_session_id
                .as_deref()
                .map(crate::agent_sessions::pane_key)
                .as_deref()
                == Some(pane_lc.as_str())
                && is_live(s)
        }) {
            return Some((row.session_id.0.to_string(), true));
        }
    }

    // Last resort, deliberately narrow: Copilot's `Notification` hook fires
    // with neither a session id nor an inherited `WT_SESSION`, and without this
    // the row would stay "Active" instead of flipping to "Waiting for input".
    // Rejects `Unknown` CLIs so a sessionless event can never land on an
    // unrelated agent's row.
    let needs_fallback = matches!(
        event,
        "agent.notification"
            | "agent.tool.starting"
            | "agent.tool.completed"
            | "agent.tool.finished"
            | "agent.tool.failed"
    );
    if needs_fallback && !matches!(cli_source, CliSource::Unknown(_)) {
        if let Some(row) = snapshot
            .iter()
            .filter(|s| s.cli_source.as_ref() == Some(cli_source) && is_live(s))
            .max_by_key(|s| s.last_activity_at_ms.unwrap_or(0))
        {
            return Some((row.session_id.0.to_string(), true));
        }
    }
    None
}

/// Master-side WT event subscriber. Bridges `connection_state`
/// notifications from the COM channel into the master's session
/// registry so that closing a pane (Ctrl+Shift+W, close-tab, hard kill)
/// reliably demotes any session bound to that pane.
///
/// It also routes `agent_event` hooks. `wtcli` publishes one COM broadcast per
/// hook invocation, and master subscribes to that stream directly, so the
/// authoritative registry is updated exactly once regardless of how many
/// helpers happen to be running. Helpers observe the same broadcast but only
/// maintain their own pane→session binding; they do not forward hooks. Shell
/// prompt markers are reconciled on this stream too, in order after births.
fn parse_native_observation_receiver_generation(value: &str) -> anyhow::Result<u64> {
    anyhow::ensure!(
        !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit()),
        "WTA_MASTER_GENERATION must be a positive decimal u64"
    );
    let generation = value
        .parse::<u64>()
        .context("parse WTA_MASTER_GENERATION")?;
    anyhow::ensure!(generation != 0, "WTA_MASTER_GENERATION must be nonzero");
    Ok(generation)
}

fn native_observation_matches_receiver(state: &MasterStateInner, generation: Option<u64>) -> bool {
    state
        .native_observation_receiver_generation
        .is_none_or(|owned| {
            state
                .native_observation_listener_ready
                .load(std::sync::atomic::Ordering::Acquire)
                && generation == Some(owned)
        })
}

async fn handle_master_wt_event(state: &Arc<MasterStateInner>, event_json: serde_json::Value) {
    let method = event_json
        .get("method")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let params = event_json
        .get("params")
        .cloned()
        .unwrap_or_else(|| serde_json::json!({}));
    if method == "pane_disposed" {
        // Terminal's shared COM event stream covers every window in this
        // instance. Control content retains its ID across moves and connection
        // restarts. SendEvent cannot emit this envelope (caller-supplied
        // broadcasts become agent_event).
        if native_observation_matches_receiver(state, params["receiver_generation"].as_u64()) {
            observe_sidebar_resume_disposal(state, &params);
        }
        return;
    }

    if method == "wt_listener_ready" {
        state
            .native_observation_listener_ready
            .store(true, std::sync::atomic::Ordering::Release);
        broadcast_session_status_change(state, None).await;
        return;
    }

    if method == "session_born_bound" {
        if !native_observation_matches_receiver(
            state,
            params
                .get("receiver_generation")
                .and_then(serde_json::Value::as_u64),
        ) {
            tracing::debug!(target: "master_wt_event", "restored birth rejected for listener readiness or receiver generation");
            return;
        }
        let field = |name| {
            params
                .get(name)
                .and_then(serde_json::Value::as_str)
                .unwrap_or("")
        };
        let key = field("agent_session_id");
        let pane = field("pane_id");
        let agent = field("agent");
        if key.is_empty()
            || key.starts_with("pane:")
            || !uuid::Uuid::parse_str(pane).is_ok_and(|pane| !pane.is_nil())
            || agent.is_empty()
            || !(crate::agent_registry::is_known_id(agent)
                || agent.strip_prefix("custom:").is_some_and(|name| {
                    !name.trim().is_empty() && !agent.contains(['\r', '\n', '\t'])
                }))
        {
            tracing::warn!(target: "master_wt_event", "ignoring incomplete restored born-bound identity");
            return;
        }
        let distro = params
            .get("wsl_distro")
            .and_then(serde_json::Value::as_str)
            .filter(|value| !value.is_empty())
            .map(str::to_owned);
        if state.native_observation_receiver_generation.is_some() {
            let predecessor = match params.get("expected_previous_binding") {
                None | Some(serde_json::Value::Null) => None,
                Some(value) => match serde_json::from_value::<
                    crate::session_registry::NativePaneBindingPredecessor,
                >(value.clone())
                {
                    Ok(value) => Some(value),
                    Err(error) => {
                        tracing::warn!(target: "master_wt_event", %error, "invalid native birth predecessor");
                        return;
                    }
                },
            };
            let location =
                distro
                    .as_ref()
                    .map_or(crate::agent_sessions::SessionLocation::Host, |distro| {
                        crate::agent_sessions::SessionLocation::Wsl {
                            distro: distro.clone(),
                        }
                    });
            let sid = acp::schema::v1::SessionId::new(key.to_string());
            let identity = crate::session_registry::SessionIdentity {
                session_id: sid.clone(),
                history_key: crate::session_registry::HistoryRowKey::new(
                    agent, location, key, None,
                ),
            };
            let applied = {
                let gate = session_lifecycle_gate(state, &sid).await;
                let _guard = gate.lock().await;
                let applied = state
                    .registry
                    .register_native_born_binding(
                        &identity,
                        pane,
                        std::path::Path::new(field("cwd")),
                        params.get("mode_epoch").and_then(serde_json::Value::as_u64),
                        predecessor.as_ref(),
                    )
                    .await;
                if applied {
                    let hook_owned = state.hook_owned.lock().await.contains(&identity);
                    if !hook_owned {
                        state.born_bound.lock().await.insert(sid);
                    }
                }
                applied
            };
            if applied {
                broadcast_session_status_change(state, None).await;
            }
            return;
        }
        let event = crate::agent_sessions::SessionEvent::SessionStarted {
            key: key.to_string(),
            cli_source: crate::session_registry::SessionHookCliSource::Known(agent.to_string())
                .into(),
            pane_session_id: pane.to_string(),
            cwd: std::path::PathBuf::from(field("cwd")),
            title: String::new(),
        };
        if let Err(error) = handle_session_born_bound(state, event, distro).await {
            tracing::warn!(target: "master_wt_event", %error, "ordered restored born-bound event failed");
            return;
        }
        return;
    }

    if method == "agent_event"
        && params.get("event").and_then(serde_json::Value::as_str)
            == Some("agent.pane.launch.source")
    {
        if let (Some(pane), Some(provider), Some(location)) = (
            params.get("pane_id").and_then(serde_json::Value::as_str),
            params.get("agent").and_then(serde_json::Value::as_str),
            params
                .get("location")
                .and_then(|value| serde_json::from_value(value.clone()).ok()),
        ) {
            if state
                .registry
                .refine_native_launch_source(pane, provider, location)
                .await
            {
                wake_history_for_active_native_panes(state).await;
                broadcast_session_status_change(state, None).await;
            }
        }
        return;
    }

    if matches!(method, "native_agent_observation" | "recover_program_badge") {
        let badge_recovery = method == "recover_program_badge";
        let badge_candidate = params
            .get("resolve_program_badge")
            .and_then(|v| v.as_bool())
            == Some(true)
            && params.get("kind").and_then(|v| v.as_str()) == Some("program_status");
        let prompt_program_revision = params.get("program_revision").and_then(|v| v.as_u64());
        match serde_json::from_value::<crate::session_registry::NativeAgentObservation>(params) {
            Ok(mut event) => {
                if !native_observation_matches_receiver(state, event.receiver_generation) {
                    tracing::debug!(target: "master_wt_event",
                        owned_generation = ?state.native_observation_receiver_generation,
                        "native observation rejected before listener readiness or for receiver generation mismatch");
                    return;
                }
                if badge_recovery {
                    if badge_candidate {
                        state
                            .registry
                            .apply_program_badge_candidate(event, false, true)
                            .await;
                        crate::wt_protocol_events::send(
                            crate::wt_protocol_events::session_registry_changed_event(),
                        );
                    }
                    return;
                }
                let is_unbound_admission = matches!(
                    event.event,
                    crate::session_registry::NativeObservationKind::Reset {
                        tracking_enabled: false
                    }
                );
                let program_status = matches!(
                    event.event,
                    crate::session_registry::NativeObservationKind::ProgramStatus { .. }
                );
                let applied = if program_status
                    || matches!(
                        event.event,
                        crate::session_registry::NativeObservationKind::ForegroundRetired { .. }
                    ) {
                    let owner = state.registry.lookup_active_by_pane(&event.pane_id).await;
                    if let Some(owner) = owner {
                        let gate = session_lifecycle_gate(state, &owner.session_id).await;
                        let _guard = gate.lock().await;
                        let current = state.registry.lookup_active_by_pane(&event.pane_id).await;
                        let same_owner = current.as_ref().is_some_and(|current| {
                            crate::session_registry::SessionIdentity::from_info(current)
                                == crate::session_registry::SessionIdentity::from_info(&owner)
                        });
                        if !same_owner && !badge_candidate {
                            return;
                        }
                        if program_status {
                            event.canonical_owned = state.hook_owned.lock().await.contains(
                                &crate::session_registry::SessionIdentity::from_info(&owner),
                            );
                        }
                        if badge_candidate {
                            state
                                .registry
                                .apply_program_badge_candidate(event, same_owner, false)
                                .await
                        } else {
                            state
                                .registry
                                .apply_native_observation_with_prompt_revision(
                                    event,
                                    prompt_program_revision,
                                )
                                .await
                        }
                    } else {
                        if badge_candidate {
                            state
                                .registry
                                .apply_program_badge_candidate(event, true, false)
                                .await
                        } else {
                            state
                                .registry
                                .apply_native_observation_with_prompt_revision(
                                    event,
                                    prompt_program_revision,
                                )
                                .await
                        }
                    }
                } else {
                    state.registry.apply_native_observation(event).await
                };
                if is_unbound_admission && applied {
                    wake_history_for_active_native_panes(state).await;
                }
                if applied {
                    broadcast_session_status_change(state, None).await;
                } else if badge_candidate {
                    crate::wt_protocol_events::send(
                        crate::wt_protocol_events::session_registry_changed_event(),
                    );
                }
            }
            Err(error) => tracing::warn!(
                target: "master_wt_event", %error, "invalid native agent observation"
            ),
        }
        return;
    }

    if method == "agent_availability_changed" {
        if params
            .get("installation_completed")
            .and_then(serde_json::Value::as_bool)
            == Some(true)
        {
            let sources: Vec<_> = state
                .history_sources
                .lock()
                .await
                .values()
                .filter(|source| source.source == crate::agent_source::AgentSource::Host)
                .cloned()
                .collect();
            let retained_host_gates: Vec<_> = state
                .history_queries
                .lock()
                .await
                .iter()
                .filter(|(key, _)| {
                    key.starts_with("warm:(Host,") || key.starts_with("model:(Host,")
                })
                .map(|(_, gate)| Arc::clone(gate))
                .collect();
            let mut gates = Vec::new();
            for source in &sources {
                source
                    .history_refresh
                    .supports_list
                    .store(true, std::sync::atomic::Ordering::Release);
                if !gates
                    .iter()
                    .any(|known| Arc::ptr_eq(known, &source.history_refresh.gate))
                {
                    gates.push(Arc::clone(&source.history_refresh.gate));
                }
            }
            for gate in retained_host_gates {
                if !gates.iter().any(|known| Arc::ptr_eq(known, &gate)) {
                    gates.push(gate);
                }
            }
            let mut contended_gates = Vec::new();
            for gate in gates {
                let try_reopen = gate.try_lock();
                if let Ok(mut refresh) = try_reopen {
                    refresh.retry_paused_history();
                } else {
                    drop(try_reopen);
                    contended_gates.push(gate);
                }
            }
            request_host_history_refresh(state);
            if !contended_gates.is_empty() {
                let state = Arc::clone(state);
                tokio::task::spawn_local(async move {
                    for gate in contended_gates {
                        gate.lock().await.retry_paused_history();
                    }
                    for source in sources {
                        if !source
                            .history_refresh
                            .retired
                            .load(std::sync::atomic::Ordering::Acquire)
                        {
                            source
                                .history_refresh
                                .supports_list
                                .store(true, std::sync::atomic::Ordering::Release);
                        }
                    }
                    request_host_history_refresh(&state);
                });
            }
        }
        return;
    }

    if method == "retire_agent_sessions" {
        handle_retire_agent_sessions_event(state, params).await;
        return;
    }

    if method == "tab_renamed" {
        let old_tab_id = params
            .get("old_tab_id")
            .and_then(|value| value.as_str())
            .unwrap_or("");
        let new_tab_id = params
            .get("new_tab_id")
            .and_then(|value| value.as_str())
            .unwrap_or("");
        if old_tab_id.is_empty() || new_tab_id.is_empty() {
            tracing::warn!(
                target: "master_wt_event",
                "tab_renamed missing old_tab_id or new_tab_id"
            );
            return;
        }
        if old_tab_id == new_tab_id {
            return;
        }
        let mut renamed_helpers = 0usize;
        let _ownership_guard = state.tab_ownership_gate.lock().await;
        {
            let mut helper_meta = state.helper_meta.lock().await;
            for recovery in helper_meta.values_mut() {
                if recovery.owner_tab_id.as_deref() == Some(old_tab_id) {
                    recovery.owner_tab_id = Some(new_tab_id.to_string());
                    renamed_helpers += 1;
                }
            }
        }
        {
            let mut pending = state.pending_session_helpers.lock().await;
            for owner_tab_id in pending.values_mut() {
                if owner_tab_id.as_deref() == Some(old_tab_id) {
                    *owner_tab_id = Some(new_tab_id.to_string());
                }
            }
        }
        {
            let mut orphaned_tabs = state.orphaned_tabs.lock().await;
            if let Some(orphan) = orphaned_tabs.remove(old_tab_id) {
                orphaned_tabs.insert(new_tab_id.to_string(), orphan);
            }
        }
        for safety in state.unresolved_owner_retirements.lock().await.values_mut() {
            safety.rekey(old_tab_id, new_tab_id);
        }
        let retirement_rekeyed = {
            let mut fences = state.tab_retirement_fences.lock().await;
            if let Some(old_fence) = fences.remove(old_tab_id) {
                let active = old_fence.active_operations > 0;
                if let Some(new_fence) = fences.get_mut(new_tab_id) {
                    if old_fence.phase == TabRetirementPhase::Fencing {
                        new_fence.phase = TabRetirementPhase::Fencing;
                    }
                    new_fence.active_operations += old_fence.active_operations;
                    new_fence
                        .outgoing_helpers
                        .extend(old_fence.outgoing_helpers);
                } else {
                    fences.insert(new_tab_id.to_string(), old_fence);
                }
                active
            } else {
                false
            }
        };
        if retirement_rekeyed {
            let mut rekeys = state.tab_retirement_rekeys.lock().await;
            let aliases = rekeys
                .keys()
                .filter(|alias| resolve_tab_retirement_id(&rekeys, alias) == old_tab_id)
                .cloned()
                .chain(std::iter::once(old_tab_id.to_string()))
                .collect::<HashSet<_>>();
            rekeys.remove(new_tab_id);
            for alias in aliases {
                if alias == new_tab_id {
                    rekeys.remove(&alias);
                } else {
                    rekeys.insert(alias, new_tab_id.to_string());
                }
            }
        }
        tracing::info!(
            target: "master_wt_event",
            old_tab_id,
            new_tab_id,
            renamed_helpers,
            retirement_rekeyed,
            "rekeyed master tab ownership after drag"
        );
        return;
    }

    if method == "tab_closed" || method == "reset_tab_session" {
        let Some(tab_id) = params.get("tab_id").and_then(|value| value.as_str()) else {
            tracing::warn!(
                target: "master_wt_event",
                method,
                "tab session close event missing tab_id"
            );
            return;
        };
        if let Err(error) = handle_close_tab_session(
            state,
            &crate::session_registry::CloseTabSessionParams {
                tab_id: tab_id.to_string(),
            },
            method == "reset_tab_session",
        )
        .await
        {
            tracing::warn!(
                target: "master_wt_event",
                method,
                tab_id,
                error = %error,
                "master-owned tab session close failed"
            );
        }
        return;
    }

    if method == "agent_event" {
        handle_master_agent_event(state, &params).await;
        return;
    }

    let shell_prompt = method == "vt_sequence"
        && params
            .get("sequence")
            .and_then(|value| value.as_str())
            .and_then(|sequence| sequence.strip_prefix("osc:133;"))
            .and_then(|payload| payload.split(';').next())
            == Some("A");
    if method != "connection_state" && !shell_prompt {
        return;
    }
    // Match the helper-side fallback in `main.rs` (line ~2048): prefer
    // `pane_id`; fall back to legacy `session_id` so a hypothetical
    // older WT build still works.
    let pane_id = params
        .get("pane_id")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .or_else(|| params.get("session_id").and_then(|v| v.as_str()))
        .unwrap_or("")
        .to_string();
    if pane_id.is_empty() {
        return;
    }
    if shell_prompt {
        reconcile_master_shell_prompt(state, &pane_id, params.get("foreground_retirement"), None)
            .await;
        return;
    }
    let pane_state = params.get("state").and_then(|v| v.as_str()).unwrap_or("");
    if pane_state == "connected" {
        state.registry.record_pane_connected(&pane_id).await;
        return;
    }
    let applied = match pane_state {
        "closed" => {
            state
                .registry
                .apply_event(crate::agent_sessions::SessionEvent::PaneClosed {
                    pane_session_id: pane_id.clone(),
                })
                .await
        }
        "failed" => {
            let reason = params
                .get("reason")
                .and_then(|v| v.as_str())
                .unwrap_or("connection failed")
                .to_string();
            state
                .registry
                .record_pane_connection_failure(
                    &pane_id,
                    &reason,
                    params
                        .get("process_started")
                        .and_then(|value| value.as_bool()),
                )
                .await
        }
        _ => return,
    };
    tracing::info!(
        target: "master_wt_event",
        pane_id = %pane_id,
        state = %pane_state,
        "applying WT connection_state event to master registry"
    );
    if applied {
        tracing::info!(
            target: "master_wt_event",
            pane_id = %pane_id,
            "broadcasting sessions/changed after WT-driven demotion"
        );
        broadcast_session_status_change(state, None).await;
    } else {
        tracing::debug!(
            target: "master_wt_event",
            pane_id = %pane_id,
            "WT connection_state event was a no-op (pane not bound to any session)"
        );
    }
}

async fn reconcile_master_shell_prompt(
    state: &Arc<MasterStateInner>,
    pane: &str,
    context: Option<&serde_json::Value>,
    helper_key: Option<&str>,
) -> bool {
    let context = match context {
        Some(value) => {
            let Ok(event) = serde_json::from_value::<crate::session_registry::NativeAgentObservation>(
                value.clone(),
            ) else {
                return false;
            };
            if !native_observation_matches_receiver(state, event.receiver_generation) {
                return false;
            }
            Some(event)
        }
        None => None,
    };
    let applied = state
        .registry
        .reconcile_raw_shell_prompt(pane, context.as_ref(), helper_key)
        .await;
    if applied {
        broadcast_session_status_change(state, None).await;
    }
    applied
}

/// Extract the session key from event variants that carry one. Returns
/// `None` for pane-only variants (PaneClosed, ConnectionFailed) — those
/// don't have a stable session id without a reverse lookup, and they
/// transition the row to a terminal state where the title doesn't need
/// refreshing anyway.
fn session_event_key(event: &crate::agent_sessions::SessionEvent) -> Option<&str> {
    use crate::agent_sessions::SessionEvent;
    match event {
        SessionEvent::QualifiedResume { identity, .. }
        | SessionEvent::QualifiedHook { identity, .. } => Some(identity.session_id.0.as_ref()),
        SessionEvent::SessionStarted { key, .. }
        | SessionEvent::SessionRenamed { key, .. }
        | SessionEvent::WorkingDirectoryChanged { key, .. }
        | SessionEvent::ToolStarting { key, .. }
        | SessionEvent::ToolCompleted { key }
        | SessionEvent::ToolReturned { key, .. }
        | SessionEvent::Notification { key, .. }
        | SessionEvent::InteractionNotification { key, .. }
        | SessionEvent::SessionStopped { key, .. }
        | SessionEvent::SessionStoppedIfOwner { key, .. }
        | SessionEvent::SessionUnbound { key, .. }
        | SessionEvent::ResumeDispatched { key }
        | SessionEvent::ResumeFailed { key, .. }
        | SessionEvent::ResumePaneAssigned { key, .. } => Some(key.as_str()),
        SessionEvent::PaneClosed { .. }
        | SessionEvent::ConnectionFailed { .. }
        | SessionEvent::ShellPrompt { .. } => None,
    }
}

/// Whether `info`'s row can be title-refreshed from `conn_cli`'s
/// `session/list`. The agent enumerates only ITS OWN cli's sessions, so a row
/// stamped with a *different* known cli (e.g. a machine-wide watched claude
/// session while this agent is copilot) can never appear in it — skip it
/// rather than issue a per-event round-trip that can't match. A `None` cli on
/// either side is treated as "attempt" (the lookup simply no-ops when the id is
/// absent).
///
/// That leniency stays safe for the destructive caller
/// ([`refresh_titles_from_listing`], which overwrites rather than fills) because
/// the session id is the real authority: an unstamped row only gets a title when
/// the listing agent actually returned that exact id, which makes it that
/// agent's own session. Reconcile is deliberately stricter — see
/// [`is_stale_host_history_row`] — because deletion cannot be justified that way.
fn row_refreshable_by_connected_agent(
    info: &crate::session_registry::SessionInfo,
    conn_cli: Option<&crate::agent_sessions::CliSource>,
) -> bool {
    match (info.cli_source.as_ref(), conn_cli) {
        (Some(row_cli), Some(conn_cli)) => row_cli == conn_cli,
        _ => true,
    }
}

/// The pooled, already-initialized agent CLI that owns a row's sessions: same
/// provider AND same execution source. Lets row-driven paths (hooks, the
/// watcher) ask the agent that can actually answer for a row instead of
/// whichever CLI master happened to launch with — master multiplexes several at
/// once and the launch one may not even be the user's current selection.
///
/// Both halves are load-bearing. Matching the provider alone would route a
/// `Wsl { Debian }` Copilot row to the *host* Copilot agent, which enumerates a
/// different `$HOME` and can never see it — the lookup would "succeed" and then
/// silently fail to find the session. Both sides pass the provider through
/// [`stamped_cli`], so a `custom:<name>` agent is reachable by the
/// `Unknown("custom")` stamp its own rows carry.
async fn agent_for_row(
    state: &MasterStateInner,
    cli: Option<&crate::agent_sessions::CliSource>,
    location: &crate::agent_sessions::SessionLocation,
    provider_id: Option<&str>,
) -> Option<Arc<AgentCli>> {
    let want = stamped_cli(cli);
    let agents: Vec<_> = state
        .agents
        .lock()
        .await
        .values()
        .filter_map(|cell| cell.get().cloned())
        .collect();
    let catalog = state.custom_agent_commands.lock().await;
    agents.into_iter().find(|agent| {
        (!uses_custom_acp_catalog(agent) || catalog.permit(agent, state).is_some())
            && provider_id.map_or_else(
                || stamped_cli(agent.cli_source.as_ref()) == want,
                |provider| agent.resolved_agent_id.eq_ignore_ascii_case(provider),
            )
            && &agent.source.session_location() == location
    })
}

async fn history_source_for_row(
    state: &MasterStateInner,
    cli: Option<&crate::agent_sessions::CliSource>,
    location: &crate::agent_sessions::SessionLocation,
    provider_id: Option<&str>,
) -> Option<Arc<HistorySource>> {
    let want = stamped_cli(cli);
    let sources: Vec<_> = state
        .history_sources
        .lock()
        .await
        .values()
        .cloned()
        .collect();
    let catalog = state.custom_agent_commands.lock().await;
    sources.into_iter().find(|source| {
        (!uses_custom_acp_catalog_for(&source.resolved_agent_id, &source.source)
            || catalog
                .permit_for(
                    &source.resolved_agent_id,
                    &source.source,
                    &source.cmd_key,
                    &source.history_refresh,
                    state,
                )
                .is_some())
            && provider_id.map_or_else(
                || stamped_cli(source.cli_source.as_ref()) == want,
                |provider| source.resolved_agent_id.eq_ignore_ascii_case(provider),
            )
            && &source.source.session_location() == location
    })
}

/// ACP replacement for the former on-disk single-session title refresh. Cheap
/// early-out: only fetch the agent's session/list when this row is synthetic.
/// The shared refresh owns history/title notifications; callers publish only
/// their own lifecycle mutations.
async fn try_refresh_title_via_acp(
    state: &Arc<MasterStateInner>,
    sid: &acp::schema::v1::SessionId,
) {
    let Some(info) = state.registry.lookup(sid).await else {
        return;
    };
    if !crate::session_registry::title_is_synthetic(&info) {
        return;
    }
    if let Some(source) = history_source_for_row(
        state,
        info.cli_source.as_ref(),
        &info.location,
        info.provider_id.as_deref(),
    )
    .await
    {
        if row_belongs_to_subject(&info, &source.resolved_agent_id, &source.source) {
            request_history_source_refresh(state, &source);
            return;
        }
    }
    // Fall back to pooled agents (e.g. model-scoped / test-injected agents
    // without a standalone `HistorySource`).
    let Some(agent) = agent_for_row(
        state,
        info.cli_source.as_ref(),
        &info.location,
        info.provider_id.as_deref(),
    )
    .await
    else {
        return;
    };
    if !row_belongs_to_agent(&info, &agent) {
        return;
    }
    // The per-agent worker owns one coalesced refresh stream. Never hold a
    // hook/ACP dispatch handler behind a slow history request.
    request_agent_history_refresh(state, &agent);
}

/// Pure async handler for the `intellterm.wta/focus_session` ExtRequest.
///
/// 1. Parses `FocusSessionParams` from `params`.
/// 2. Looks the SessionId up in `state.registry`. Miss → `NotFound`.
/// 3. Requires the row to carry a `pane_session_id` (registry rows
///    created before B-3 may not). Missing → `InvalidRequest` so the
///    caller knows the row is unfocusable rather than "doesn't exist".
/// 4. Requires `state.wt` to be `Some` (CliChannel available). None →
///    a structured error; helper falls back to legacy focus path.
/// 5. Dispatches `wt.request("focus_pane", { session_id: <pane_guid> })`.
///    Wraps any wtcli failure in `internal_error` with the underlying
///    stderr-style message so the helper can log it.
///
/// Returned `ExtResponse` is `{ "ok": true, "pane_session_id": "..." }`
/// on success — the helper doesn't strictly need the echo today but it
/// makes the wire trace self-documenting and gives us room to add
/// e.g. `restored_from_stash: true` later without changing the method
/// signature.
///
/// Factored out so unit tests can exercise it with a mock `WtChannel`
/// + an `InMemoryRegistry` without standing up a `HelperHandler` /
/// agent CLI / pipe pair.
pub(crate) async fn handle_focus_session(
    state: &MasterStateInner,
    parsed: &crate::session_registry::FocusSessionParams,
) -> acp::Result<acp::schema::v1::ExtResponse> {
    let info = state
        .registry
        .lookup(&parsed.session_id)
        .await
        .ok_or_else(|| {
            tracing::info!(
                target: "master",
                op = "focus_session",
                session_id = ?parsed.session_id,
                "session not in registry; nothing to focus"
            );
            acp::Error::resource_not_found(None).data(serde_json::json!({
                "session_id": parsed.session_id,
                "reason": "session_id not in master registry"
            }))
        })?;

    let pane_session_id = info.pane_session_id.clone().ok_or_else(|| {
        tracing::warn!(
            target: "master",
            op = "focus_session",
            session_id = ?parsed.session_id,
            "registry row has no pane_session_id; cannot focus"
        );
        acp::Error::invalid_request().data(serde_json::json!({
            "session_id": parsed.session_id,
            "reason": "session has no associated WT pane"
        }))
    })?;

    let wt = state.wt.as_ref().ok_or_else(|| {
        tracing::warn!(
            target: "master",
            op = "focus_session",
            session_id = ?parsed.session_id,
            "WtChannel unavailable; helper must fall back to legacy focus"
        );
        acp::Error::internal_error().data(serde_json::json!({
            "reason": "focus channel unavailable"
        }))
    })?;

    match wt
        .request(
            "focus_pane",
            serde_json::json!({ "session_id": pane_session_id }),
        )
        .await
    {
        Ok(_) => {
            tracing::info!(
                target: "master",
                op = "focus_session",
                session_id = ?parsed.session_id,
                pane_session_id = %pane_session_id,
                "focus dispatched"
            );
            let resp_json = serde_json::json!({
                "ok": true,
                "pane_session_id": pane_session_id,
            });
            let raw = serde_json::value::to_raw_value(&resp_json)
                .expect("trivial JSON value always serializes");
            Ok(acp::schema::v1::ExtResponse::new(raw.into()))
        }
        Err(err) => {
            tracing::warn!(
                target: "master",
                op = "focus_session",
                session_id = ?parsed.session_id,
                pane_session_id = %pane_session_id,
                error = %err,
                "wtcli focus_pane failed"
            );
            Err(acp::Error::internal_error().data(serde_json::json!({
                "reason": "wtcli focus_pane failed",
                "message": err.to_string(),
            })))
        }
    }
}

async fn handle_session_resume_dispatched(
    state: &MasterStateInner,
    parsed: &crate::session_registry::SessionResumeDispatchedParams,
) -> acp::Result<acp::schema::v1::ExtResponse> {
    // TODO(Task A merge): keep this check-and-flip on the expanded reducer-owned status field.
    let (flipped, current_status) = state
        .registry
        .mark_resume_dispatched(&parsed.sid)
        .await
        .unwrap_or((false, "Idle".to_string()));
    if flipped {
        broadcast_ext_to_helpers(
            state,
            crate::session_registry::build_sessions_changed_notification(),
        )
        .await;
    }
    let body = crate::session_registry::SessionResumeDispatchedResponse {
        flipped,
        current_status,
    };
    let raw = serde_json::value::to_raw_value(&body).expect("resume response serializes");
    Ok(acp::schema::v1::ExtResponse::new(raw.into()))
}

async fn handle_session_focus(
    state: &MasterStateInner,
    parsed: &crate::session_registry::SessionFocusParams,
) -> acp::Result<acp::schema::v1::ExtResponse> {
    let Some(info) = state.registry.lookup(&parsed.sid).await else {
        let body = crate::session_registry::SessionFocusResponse {
            focused: false,
            pane_session_id: None,
            reason: Some("no_pane".to_string()),
            detail: Some("session id is not in the master registry".to_string()),
        };
        let raw = serde_json::value::to_raw_value(&body).expect("focus response serializes");
        return Ok(acp::schema::v1::ExtResponse::new(raw.into()));
    };
    let Some(pane_session_id) = info.pane_session_id.clone() else {
        let body = crate::session_registry::SessionFocusResponse {
            focused: false,
            pane_session_id: None,
            reason: Some("no_pane".to_string()),
            detail: None,
        };
        let raw = serde_json::value::to_raw_value(&body).expect("focus response serializes");
        return Ok(acp::schema::v1::ExtResponse::new(raw.into()));
    };
    let Some(wt) = state.wt.as_ref() else {
        let body = crate::session_registry::SessionFocusResponse {
            focused: false,
            pane_session_id: Some(pane_session_id),
            reason: Some("wtcli_error".to_string()),
            detail: Some("focus channel unavailable".to_string()),
        };
        let raw = serde_json::value::to_raw_value(&body).expect("focus response serializes");
        return Ok(acp::schema::v1::ExtResponse::new(raw.into()));
    };
    match wt
        .request(
            "focus_pane",
            serde_json::json!({ "session_id": pane_session_id }),
        )
        .await
    {
        Ok(_) => {
            let body = crate::session_registry::SessionFocusResponse {
                focused: true,
                pane_session_id: Some(pane_session_id),
                reason: None,
                detail: None,
            };
            let raw = serde_json::value::to_raw_value(&body).expect("focus response serializes");
            Ok(acp::schema::v1::ExtResponse::new(raw.into()))
        }
        Err(err) => {
            let detail = err.to_string();
            let not_found =
                detail.to_ascii_lowercase().contains("not found") || detail.contains("0x80070490");
            if not_found {
                let mut demoted = info;
                demoted.status = Some(crate::agent_sessions::AgentStatus::Ended);
                demoted.pane_session_id = None;
                state.registry.upsert(demoted).await;
                broadcast_ext_to_helpers(
                    state,
                    crate::session_registry::build_sessions_changed_notification(),
                )
                .await;
            }
            let body = crate::session_registry::SessionFocusResponse {
                focused: false,
                pane_session_id: None,
                reason: Some(
                    if not_found {
                        "not_found"
                    } else {
                        "wtcli_error"
                    }
                    .to_string(),
                ),
                detail: Some(detail),
            };
            let raw = serde_json::value::to_raw_value(&body).expect("focus response serializes");
            Ok(acp::schema::v1::ExtResponse::new(raw.into()))
        }
    }
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
