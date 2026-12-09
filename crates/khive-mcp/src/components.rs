//! Daemon component registry (ADR-119): host-supervised, daemon-role-only
//! long-running work beside the verb plane.
//!
//! A daemon component is not a verb. It is host-constructed background work
//! (channel ingest loops, drains, maintenance scans) supervised by this
//! registry for cancellation, restart budgets, backoff, health, and bounded
//! shutdown. External components register at link time through `inventory`
//! (ADR-119 Amendment 1), so a distribution binary's components participate
//! without this crate naming any of them. The host additionally contributes
//! dynamic `schedule-tick`, `blob-upload-sweep`, and configured channel outbox
//! registrations when their resolved packs supply writable state; a plain
//! core build still has an empty external inventory.
//!
//! Supervision joins the daemon's existing shutdown path: every supervisor
//! task is registered through `track_background_task`, and cancellation
//! arrives via [`khive_runtime::daemon_shutdown_token`], which the daemon
//! cancels before `drain()` — so each component's bounded shutdown runs
//! inside the drain wait.
//!
//! Blocking work inside a component must use a bounded blocking pool
//! (`spawn_blocking`) or a subprocess boundary; a component future must not
//! occupy an async runtime worker with synchronous work.
//!
//! Production startup runs after the daemon has bound its socket, restricted
//! its permissions, and written its PID file while holding the boot guard.
//! A candidate that fails establishment starts no components. The daemon's
//! teardown guard still cancels components on every exit, including unwinding
//! from the startup callback; normal shutdown joins them inside drain.
//! Components must remain idempotent across ordinary crash/restart delivery.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, SystemTime};

use tokio_util::sync::CancellationToken;

use crate::server::KhiveMcpServer;

mod backoff;
#[cfg(all(test, feature = "pack-blob", feature = "pack-schedule"))]
use backoff::restart_delay_ms;
use backoff::Backoff;

/// How the host reacts when a component's future resolves with an error.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RestartClass {
    /// Never restarted; any failure is terminal.
    Never,
    /// Restarted after a retryable failure, within the registration's budget.
    OnFailure,
}

/// Component-reported failure. The author classifies; the host acts only on
/// the classification.
#[derive(Debug)]
pub enum ComponentError {
    /// Transient: eligible for restart under the budget (backend unavailable,
    /// transient resolution failure).
    Retryable(String),
    /// Cannot change within the process lifetime (contradictory
    /// configuration, schema/contract incompatibility). Terminal immediately,
    /// no restart, budget irrelevant.
    Permanent(String),
}

impl std::fmt::Display for ComponentError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ComponentError::Retryable(e) => write!(f, "retryable: {e}"),
            ComponentError::Permanent(e) => write!(f, "permanent: {e}"),
        }
    }
}

/// Future returned by a component start function.
pub type ComponentFuture =
    std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), ComponentError>> + Send>>;

/// Start function collected at link time. Receives the host context and
/// returns the component's long-running future.
pub type ComponentStart = fn(HostContext) -> ComponentFuture;

/// Link-time registration of one daemon component.
///
/// Submitted via `inventory::submit!` from the crate that owns the component.
/// The host constructs and supervises; registrations are collected only at
/// daemon startup — non-daemon roles never start components.
pub struct DaemonComponentRegistration {
    /// Stable component name: health rows, logs, and the startup roster.
    pub name: &'static str,
    pub restart: RestartClass,
    /// Restart budget for retryable failures over the daemon process
    /// lifetime. Exhaustion is terminal (`Unhealthy`); the host never
    /// hot-loops a failing component.
    pub max_restarts: u32,
    pub backoff_initial_ms: u64,
    pub backoff_max_ms: u64,
    /// Bound on the wait for the component to observe cooperative
    /// cancellation before the host aborts its task.
    pub shutdown_timeout_ms: u64,
    pub start: ComponentStart,
}

inventory::collect!(DaemonComponentRegistration);

type ComponentFactory = Arc<dyn Fn(HostContext) -> ComponentFuture + Send + Sync + 'static>;

type ResidentFactory =
    Arc<dyn Fn(HostContext, Arc<khive_channel::ChannelRegistry>) -> ComponentFuture + Send + Sync>;

type IngressResidentFactory = Arc<
    dyn Fn(
            HostContext,
            Arc<khive_channel::ChannelRegistry>,
            khive_runtime::comm_recipient::RecipientIngress,
        ) -> ComponentFuture
        + Send
        + Sync,
>;

type RecipientEnrollmentFn = Arc<
    dyn Fn(
            Option<&toml::Value>,
        ) -> Result<
            khive_runtime::comm_recipient::RecipientEnrollment,
            khive_runtime::RuntimeError,
        > + Send
        + Sync,
>;

/// Work a component's host runs once supervision of it has ended for good:
/// after a permanent failure, an exhausted restart budget, a clean finish, or
/// the daemon's shutdown.
type FinalStop =
    Arc<dyn Fn() -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> + Send + Sync>;

/// The recipient-ingress authority of the runtime the comm pack is bound to,
/// claimed by `run_with_registrations` before any pack was constructed
/// (ADR-105, amendments of 2026-10-30 and 2026-12-02). The server holds it and
/// registers each ingress resident's channel under it; no pack, verb or
/// resident receives it.
pub(crate) struct RecipientIngressHost {
    runtime: khive_runtime::KhiveRuntime,
    authority: khive_runtime::comm_recipient::IngressAuthority,
}

impl RecipientIngressHost {
    /// Claim `runtime`'s ingress authority. Call before the runtime is handed
    /// to pack loading, which seals it. `None` when it was already claimed.
    pub(crate) fn claim(runtime: &khive_runtime::KhiveRuntime) -> Option<Arc<Self>> {
        match runtime.claim_ingress_authority() {
            Ok(authority) => Some(Arc::new(Self {
                runtime: runtime.clone(),
                authority,
            })),
            Err(error) => {
                tracing::warn!(
                    error = %error,
                    "recipient ingress authority unavailable; residents with recipient \
                     ingress will not start"
                );
                None
            }
        }
    }

    pub(crate) fn runtime(&self) -> &khive_runtime::KhiveRuntime {
        &self.runtime
    }
}

#[derive(Clone)]
enum ResidentStart {
    Plain(ResidentFactory),
    Ingress {
        kind: String,
        slug: String,
        enrollment: RecipientEnrollmentFn,
        start: IngressResidentFactory,
    },
}

/// One caller-owned resident, supervised beside the host's channel loops.
///
/// Register through [`crate::serve::ServeRegistrations`] before serving. The
/// factory receives the same immutable channel registry as the builtin loops,
/// and is called again after an eligible retryable failure. Capture component
/// state in the factory; observe the context's cancellation token when stopping.
/// Only persistent daemon boots start these residents.
#[derive(Clone)]
pub struct ResidentComponentRegistration {
    pub name: &'static str,
    pub restart: RestartClass,
    pub max_restarts: u32,
    pub backoff_initial_ms: u64,
    pub backoff_max_ms: u64,
    pub shutdown_timeout_ms: u64,
    start: ResidentStart,
}

impl ResidentComponentRegistration {
    /// Use the host's normal retry and shutdown defaults for a captured factory.
    pub fn new(
        name: &'static str,
        start: impl Fn(HostContext, Arc<khive_channel::ChannelRegistry>) -> ComponentFuture
            + Send
            + Sync
            + 'static,
    ) -> Self {
        Self {
            name,
            restart: RestartClass::OnFailure,
            max_restarts: 5,
            backoff_initial_ms: 1_000,
            backoff_max_ms: 60_000,
            shutdown_timeout_ms: 5_000,
            start: ResidentStart::Plain(Arc::new(start)),
        }
    }

    /// A resident that commits inbound deliveries for one transport channel
    /// (ADR-105, amendment of 2026-12-02).
    ///
    /// Before every start, the first and each supervised restart, the host
    /// reads the configuration value registered under this resident's name,
    /// runs the component's configuration validator on it, then `enrollment`,
    /// and registers the exact `(kind, slug)` with the enrolled recipient, the
    /// host's resolved actor ([`HostContext::actor`]) and its resolved write
    /// namespace ([`HostContext::namespace`]) on the runtime the comm pack is
    /// bound to. The new [`RecipientIngress`] is the start function's third
    /// argument, by value, so a handle from an earlier start refuses. The
    /// resident commits through [`KhiveMcpServer::recipient_ingress_runtime`].
    /// The registration ends when the resident stops for good or the daemon
    /// shuts down.
    ///
    /// `enrollment` is a pure function of the configuration value and returns
    /// the enrolled recipient only. A validator rejection, an enrollment error,
    /// a host with no resolved actor, or a server that holds no ingress
    /// authority (one not started through `run_with_registrations`) registers
    /// nothing and leaves the resident permanently failed, naming it, its
    /// `(kind, slug)` and the reason.
    ///
    /// [`RecipientIngress`]: khive_runtime::comm_recipient::RecipientIngress
    pub fn with_recipient_ingress(
        name: &'static str,
        kind: impl Into<String>,
        slug: impl Into<String>,
        enrollment: impl Fn(
                Option<&toml::Value>,
            ) -> Result<
                khive_runtime::comm_recipient::RecipientEnrollment,
                khive_runtime::RuntimeError,
            > + Send
            + Sync
            + 'static,
        start: impl Fn(
                HostContext,
                Arc<khive_channel::ChannelRegistry>,
                khive_runtime::comm_recipient::RecipientIngress,
            ) -> ComponentFuture
            + Send
            + Sync
            + 'static,
    ) -> Self {
        Self {
            start: ResidentStart::Ingress {
                kind: kind.into(),
                slug: slug.into(),
                enrollment: Arc::new(enrollment),
                start: Arc::new(start),
            },
            ..Self::new(name, |_, _| Box::pin(async { Ok(()) }))
        }
    }

    fn ingress_route(&self) -> Option<(&str, &str)> {
        match &self.start {
            ResidentStart::Plain(_) => None,
            ResidentStart::Ingress { kind, slug, .. } => Some((kind.as_str(), slug.as_str())),
        }
    }

    /// Whether this resident registers recipient ingress, which makes it a
    /// process-local callback of the boot that claims the authority.
    pub(crate) fn has_recipient_ingress(&self) -> bool {
        self.ingress_route().is_some()
    }

    fn bind(
        &self,
        channels: Arc<khive_channel::ChannelRegistry>,
        ingress_host: Option<Arc<RecipientIngressHost>>,
    ) -> (ComponentRegistration, Option<FinalStop>) {
        let mut final_stop: Option<FinalStop> = None;
        let start: ComponentFactory = match &self.start {
            ResidentStart::Plain(start) => {
                let start = start.clone();
                Arc::new(move |context| start(context, channels.clone()))
            }
            ResidentStart::Ingress {
                kind,
                slug,
                enrollment,
                start,
            } => {
                // Each start registers again, which ends the previous start's
                // handle; the registration itself ends once, when supervision
                // of this resident ends for good.
                if let Some(host) = &ingress_host {
                    let (host, kind, slug) = (host.clone(), kind.clone(), slug.clone());
                    final_stop = Some(Arc::new(move || {
                        let (host, kind, slug) = (host.clone(), kind.clone(), slug.clone());
                        Box::pin(async move {
                            if let Err(error) = host
                                .runtime
                                .unregister_recipient_ingress(&host.authority, &kind, &slug)
                                .await
                            {
                                tracing::warn!(
                                    kind = %kind,
                                    slug = %slug,
                                    error = %error,
                                    "recipient ingress unregistration failed"
                                );
                            }
                        })
                    }));
                }
                let name = self.name;
                let (kind, slug, enrollment, start) = (
                    kind.clone(),
                    slug.clone(),
                    enrollment.clone(),
                    start.clone(),
                );
                Arc::new(move |context: HostContext| -> ComponentFuture {
                    let host = ingress_host.clone();
                    let channels = channels.clone();
                    let (kind, slug, enrollment, start) = (
                        kind.clone(),
                        slug.clone(),
                        enrollment.clone(),
                        start.clone(),
                    );
                    Box::pin(async move {
                        let refused = |reason: String| {
                            ComponentError::Permanent(format!(
                                "resident {name:?} recipient ingress ({kind}, {slug}) not started: {reason}"
                            ))
                        };
                        let host = host.ok_or_else(|| {
                            refused(
                                "this server holds no recipient-ingress authority; register \
                                 the resident through run_with_registrations"
                                    .into(),
                            )
                        })?;
                        let actor = context
                            .actor()
                            .map(str::to_owned)
                            .ok_or_else(|| refused("the host has no resolved actor".into()))?;
                        let namespace = context.namespace().to_owned();
                        let config = host.runtime.config();
                        let value = config.channel.get(name);
                        config
                            .channel_config_validators
                            .validate_component(name, value)
                            .map_err(|error| {
                                refused(format!("its configuration was refused: {error}"))
                            })?;
                        let enrolled = enrollment(value)
                            .map_err(|error| refused(format!("enrollment failed: {error}")))?;
                        let handle = host
                            .runtime
                            .register_recipient_ingress(
                                &host.authority,
                                &kind,
                                &slug,
                                enrolled,
                                &actor,
                                &namespace,
                            )
                            .await
                            .map_err(|error| refused(format!("registration refused: {error}")))?;
                        start(context, channels, handle).await
                    })
                })
            }
        };
        (
            ComponentRegistration {
                name: self.name,
                restart: self.restart,
                max_restarts: self.max_restarts,
                backoff_initial_ms: self.backoff_initial_ms,
                backoff_max_ms: self.backoff_max_ms,
                shutdown_timeout_ms: self.shutdown_timeout_ms,
                start,
            },
            final_stop,
        )
    }
}

/// Refuse name collisions before any loop or supervisor starts. Existing linked
/// registrations retain their own behavior; caller registrations cannot obscure
/// their health rows or those of a host-owned component.
pub(crate) fn validate_resident_components(
    residents: &[ResidentComponentRegistration],
) -> anyhow::Result<()> {
    let mut names: std::collections::HashSet<&str> =
        inventory::iter::<DaemonComponentRegistration>()
            .map(|registration| registration.name)
            .collect();
    names.extend([
        SCHEDULE_COMPONENT_NAME,
        BLOB_UPLOAD_COMPONENT_NAME,
        EMAIL_OUTBOUND_COMPONENT_NAME,
        TELEGRAM_OUTBOUND_COMPONENT_NAME,
    ]);
    let mut routes: std::collections::HashSet<(&str, &str)> = std::collections::HashSet::new();
    for resident in residents {
        if resident.name.is_empty()
            || resident
                .name
                .chars()
                .any(|c| c.is_whitespace() || c.is_control())
        {
            anyhow::bail!(
                "resident component name must be nonempty without whitespace or control characters"
            );
        }
        if !names.insert(resident.name) {
            anyhow::bail!("duplicate resident component name {:?}", resident.name);
        }
        if let Some((kind, slug)) = resident.ingress_route() {
            if [kind, slug].iter().any(|part| {
                part.is_empty() || part.chars().any(|c| c.is_whitespace() || c.is_control())
            }) {
                anyhow::bail!(
                    "resident {:?} needs a recipient ingress kind and slug without whitespace",
                    resident.name
                );
            }
            if !routes.insert((kind, slug)) {
                anyhow::bail!("two residents register recipient ingress for {kind:?}/{slug:?}");
            }
        }
    }
    Ok(())
}

pub(crate) fn start_resident_components(
    residents: &[ResidentComponentRegistration],
    channels: Arc<khive_channel::ChannelRegistry>,
    server: &KhiveMcpServer,
) -> usize {
    start_supervised(
        residents
            .iter()
            .map(|resident| resident.bind(channels.clone(), server.recipient_ingress_host()))
            .collect(),
        server,
        khive_runtime::daemon_shutdown_token(),
        component_health().clone(),
    )
}

#[derive(Clone)]
struct ComponentRegistration {
    name: &'static str,
    restart: RestartClass,
    max_restarts: u32,
    backoff_initial_ms: u64,
    backoff_max_ms: u64,
    shutdown_timeout_ms: u64,
    start: ComponentFactory,
}

impl From<&'static DaemonComponentRegistration> for ComponentRegistration {
    fn from(reg: &'static DaemonComponentRegistration) -> Self {
        let start = reg.start;
        Self {
            name: reg.name,
            restart: reg.restart,
            max_restarts: reg.max_restarts,
            backoff_initial_ms: reg.backoff_initial_ms,
            backoff_max_ms: reg.backoff_max_ms,
            shutdown_timeout_ms: reg.shutdown_timeout_ms,
            start: Arc::new(move |ctx| start(ctx)),
        }
    }
}

#[cfg(feature = "pack-schedule")]
const SCHEDULE_COMPONENT_NAME: &str = "schedule-tick";
pub(crate) const EMAIL_OUTBOUND_COMPONENT_NAME: &str = "email-outbound";
pub(crate) const TELEGRAM_OUTBOUND_COMPONENT_NAME: &str = "telegram-outbound";
#[cfg(feature = "pack-schedule")]
const SCHEDULE_MAX_RESTARTS: u32 = 5;
#[cfg(feature = "pack-schedule")]
const SCHEDULE_BACKOFF_INITIAL_MS: u64 = 1_000;
#[cfg(feature = "pack-schedule")]
const SCHEDULE_BACKOFF_MAX_MS: u64 = 60_000;
#[cfg(feature = "pack-schedule")]
const SCHEDULE_SHUTDOWN_TIMEOUT_MS: u64 = 5_000;

#[cfg(feature = "pack-schedule")]
fn schedule_component_registration(
    runtime: khive_runtime::KhiveRuntime,
    interval: Duration,
) -> ComponentRegistration {
    ComponentRegistration {
        name: SCHEDULE_COMPONENT_NAME,
        restart: RestartClass::OnFailure,
        max_restarts: SCHEDULE_MAX_RESTARTS,
        backoff_initial_ms: SCHEDULE_BACKOFF_INITIAL_MS,
        backoff_max_ms: SCHEDULE_BACKOFF_MAX_MS,
        shutdown_timeout_ms: SCHEDULE_SHUTDOWN_TIMEOUT_MS,
        start: Arc::new(move |ctx| {
            Box::pin(crate::pending_events::schedule_tick_loop(
                runtime.clone(),
                ctx,
                interval,
            ))
        }),
    }
}

#[cfg(feature = "pack-blob")]
const BLOB_UPLOAD_COMPONENT_NAME: &str = "blob-upload-sweep";

/// Service obligations without an idle-retirement completion contract.
/// Unknown linked components stay named and ineligible; a registration is
/// never silently treated as expendable cache maintenance.
pub(crate) fn idle_retirement_obligations(server: &KhiveMcpServer) -> Vec<String> {
    let mut obligations: Vec<String> = inventory::iter::<DaemonComponentRegistration>()
        .map(|registration| format!("unclassified_component:{}", registration.name))
        .collect();
    #[cfg(not(feature = "pack-blob"))]
    let _ = server;
    #[cfg(feature = "pack-blob")]
    if server.blob_upload_manager().is_some() {
        obligations.push(format!("service_obligation:{BLOB_UPLOAD_COMPONENT_NAME}"));
    }
    obligations.sort();
    obligations.dedup();
    obligations
}

#[cfg(feature = "pack-blob")]
fn blob_upload_component_registration(
    manager: Arc<khive_pack_blob::uploads::UploadManager>,
) -> ComponentRegistration {
    ComponentRegistration {
        name: BLOB_UPLOAD_COMPONENT_NAME,
        restart: RestartClass::OnFailure,
        max_restarts: 5,
        backoff_initial_ms: 1_000,
        backoff_max_ms: 60_000,
        shutdown_timeout_ms: 5_000,
        start: Arc::new(move |ctx| Box::pin(blob_upload_sweep_loop(manager.clone(), ctx))),
    }
}

#[cfg(feature = "pack-blob")]
async fn blob_upload_sweep_loop(
    manager: Arc<khive_pack_blob::uploads::UploadManager>,
    ctx: HostContext,
) -> Result<(), ComponentError> {
    let interval = manager.sweep_interval();
    let mut ticker = tokio::time::interval_at(tokio::time::Instant::now() + interval, interval);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            biased;
            _ = ctx.cancellation().cancelled() => return Ok(()),
            _ = ticker.tick() => {}
        }
        match manager.sweep().await {
            Ok(_) => ctx.heartbeat(),
            Err(error) => {
                tracing::warn!(%error, "blob upload sweep failed; retrying at the next tick");
            }
        }
    }
}

#[cfg(any(feature = "channel-email", feature = "channel-telegram"))]
fn channel_component_registration(
    name: &'static str,
    start: ComponentFactory,
) -> ComponentRegistration {
    ComponentRegistration {
        name,
        restart: RestartClass::OnFailure,
        max_restarts: 5,
        backoff_initial_ms: 1_000,
        backoff_max_ms: 60_000,
        shutdown_timeout_ms: 5_000,
        start,
    }
}

#[cfg(any(feature = "channel-email", feature = "channel-telegram"))]
pub(crate) fn start_channel_component(
    name: &'static str,
    server: &KhiveMcpServer,
    start: impl Fn(HostContext) -> ComponentFuture + Send + Sync + 'static,
) {
    start_component_registrations(
        vec![channel_component_registration(name, Arc::new(start))],
        server,
        khive_runtime::daemon_shutdown_token(),
        component_health().clone(),
    );
}

/// Supervisor-observed component state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ComponentState {
    Running,
    /// Failed retryably; restart pending or in backoff.
    Degraded,
    /// Terminal clean stop: cooperative cancellation or clean completion.
    Stopped,
    /// Terminal failure: permanent error or exhausted restart budget.
    Unhealthy,
}

#[derive(Clone, Debug)]
pub struct ComponentStatus {
    pub state: ComponentState,
    pub restart_count: u32,
    pub last_error: Option<String>,
    pub last_start: Option<SystemTime>,
    pub last_heartbeat: Option<SystemTime>,
}

impl Default for ComponentStatus {
    fn default() -> Self {
        Self {
            state: ComponentState::Running,
            restart_count: 0,
            last_error: None,
            last_start: None,
            last_heartbeat: None,
        }
    }
}

/// Process-local component status registry. Operator-visible through
/// structured logs; the snapshot is in-process only — ADR-119 adds no generic
/// wire surface for it. ADR-106's narrow schedule-attempt timestamp is tracked
/// separately by `KhiveMcpServer` and is not a serialization of these rows.
#[derive(Clone, Default)]
pub struct HealthReporter {
    inner: Arc<Mutex<HashMap<&'static str, ComponentStatus>>>,
}

impl HealthReporter {
    fn with_entry(&self, name: &'static str, f: impl FnOnce(&mut ComponentStatus)) {
        let mut map = self.inner.lock().expect("component health lock");
        f(map.entry(name).or_default());
    }

    fn record_start(&self, name: &'static str, restart_count: u32) {
        self.with_entry(name, |s| {
            s.state = ComponentState::Running;
            s.restart_count = restart_count;
            s.last_start = Some(SystemTime::now());
        });
    }

    fn record_state(&self, name: &'static str, state: ComponentState, error: Option<String>) {
        self.with_entry(name, |s| {
            s.state = state;
            if error.is_some() {
                s.last_error = error;
            }
        });
    }

    fn heartbeat(&self, name: &'static str) {
        self.with_entry(name, |s| s.last_heartbeat = Some(SystemTime::now()));
    }

    pub fn status(&self, name: &str) -> Option<ComponentStatus> {
        self.inner
            .lock()
            .expect("component health lock")
            .get(name)
            .cloned()
    }

    pub fn snapshot(&self) -> Vec<(&'static str, ComponentStatus)> {
        let map = self.inner.lock().expect("component health lock");
        let mut rows: Vec<_> = map.iter().map(|(k, v)| (*k, v.clone())).collect();
        rows.sort_by_key(|(k, _)| *k);
        rows
    }
}

/// The process-wide reporter used by [`start_daemon_components`].
pub fn component_health() -> &'static HealthReporter {
    static HEALTH: OnceLock<HealthReporter> = OnceLock::new();
    HEALTH.get_or_init(HealthReporter::default)
}

/// Lifecycle and dispatch context handed to a component (ADR-119 Amendment 1).
///
/// Carries the daemon's dispatch handle plus the resolved actor and write
/// namespace, and the component's lifecycle services. It is deliberately not
/// a service locator: components needing more capture it in their own
/// registration crate.
///
/// The dispatch handle is [`KhiveMcpServer`]; its
/// [`dispatch_request_local`](KhiveMcpServer::dispatch_request_local) surface
/// is the in-process path that does not apply the wire-only
/// `Visibility::Subhandler` gate — a component can therefore reach
/// daemon-internal verbs (the ingest class) that the MCP wire surface
/// rejects.
#[derive(Clone)]
pub struct HostContext {
    server: KhiveMcpServer,
    actor: Option<String>,
    namespace: String,
    cancellation: CancellationToken,
    name: &'static str,
    health: HealthReporter,
}

impl HostContext {
    pub(crate) fn new(
        server: KhiveMcpServer,
        cancellation: CancellationToken,
        name: &'static str,
        health: HealthReporter,
    ) -> Self {
        Self {
            actor: server.actor_id().map(str::to_string),
            namespace: server.default_namespace().to_string(),
            server,
            cancellation,
            name,
            health,
        }
    }

    pub fn server(&self) -> &KhiveMcpServer {
        &self.server
    }

    pub fn actor(&self) -> Option<&str> {
        self.actor.as_deref()
    }

    pub fn namespace(&self) -> &str {
        &self.namespace
    }

    /// Cancelled when the daemon shuts down (or the supervisor is torn down).
    /// A component's main loop must observe this and return promptly; the
    /// host aborts the task after `shutdown_timeout_ms` otherwise.
    pub fn cancellation(&self) -> &CancellationToken {
        &self.cancellation
    }

    pub fn name(&self) -> &'static str {
        self.name
    }

    /// Record a liveness heartbeat. A supervised loop should call this once
    /// per successful cycle so the health row distinguishes "alive and
    /// quiet" from "wedged" — a frozen `last_heartbeat` under a `Running`
    /// state is the wedge signal.
    pub fn heartbeat(&self) {
        self.health.heartbeat(self.name);
    }
}

/// Collect link-time registrations and start supervision for each under the
/// daemon's shutdown token. Returns the number of components started.
///
/// Always logs the enumerated roster (names and count) — including the empty
/// one — so zero-components-where-N-expected is one visible line at daemon
/// startup. Call only from a daemon-role process.
pub fn start_daemon_components(server: &KhiveMcpServer) -> usize {
    start_daemon_components_with_schedule(server, None)
}

/// Start linked components and the host-owned schedule and upload loops.
/// Dynamic registrations capture the exact registered pack state; rebuilding
/// a pack here would lose its in-memory state or use another backend.
pub(crate) fn start_daemon_components_with_schedule(
    server: &KhiveMcpServer,
    schedule_runtime: Option<khive_runtime::KhiveRuntime>,
) -> usize {
    #[cfg(feature = "pack-blob")]
    let regs = component_registrations(schedule_runtime, server.blob_upload_manager());
    #[cfg(not(feature = "pack-blob"))]
    let regs = component_registrations(schedule_runtime);
    start_component_registrations(
        regs,
        server,
        khive_runtime::daemon_shutdown_token(),
        component_health().clone(),
    )
}

fn component_registrations(
    schedule_runtime: Option<khive_runtime::KhiveRuntime>,
    #[cfg(feature = "pack-blob")] upload_manager: Option<
        Arc<khive_pack_blob::uploads::UploadManager>,
    >,
) -> Vec<ComponentRegistration> {
    let linked: Vec<&'static DaemonComponentRegistration> =
        inventory::iter::<DaemonComponentRegistration>().collect();
    let regs: Vec<ComponentRegistration> = linked
        .into_iter()
        .map(ComponentRegistration::from)
        .collect();
    #[cfg(any(feature = "pack-schedule", feature = "pack-blob"))]
    let mut regs = regs;
    // Defense in depth for callers outside the normal serve constructor: the
    // schedule loop begins every tick with stale-claim reclaim DML, so a
    // read-only assigned runtime must never become a supervised component.
    #[cfg(not(feature = "pack-schedule"))]
    let _ = schedule_runtime;
    #[cfg(feature = "pack-schedule")]
    if let Some(runtime) = schedule_runtime.filter(|runtime| !runtime.is_read_only()) {
        regs.push(schedule_component_registration(
            runtime,
            crate::pending_events::tick_interval_from_env(),
        ));
    }
    #[cfg(feature = "pack-blob")]
    if let Some(manager) = upload_manager {
        regs.push(blob_upload_component_registration(manager));
    }
    regs
}

#[cfg(all(test, feature = "pack-blob", feature = "pack-schedule"))]
fn start_components(
    regs: &[&'static DaemonComponentRegistration],
    server: &KhiveMcpServer,
    parent: CancellationToken,
    health: HealthReporter,
) -> usize {
    start_component_registrations(
        regs.iter()
            .copied()
            .map(ComponentRegistration::from)
            .collect(),
        server,
        parent,
        health,
    )
}

fn start_component_registrations(
    regs: Vec<ComponentRegistration>,
    server: &KhiveMcpServer,
    parent: CancellationToken,
    health: HealthReporter,
) -> usize {
    start_supervised(
        regs.into_iter().map(|reg| (reg, None)).collect(),
        server,
        parent,
        health,
    )
}

fn start_supervised(
    regs: Vec<(ComponentRegistration, Option<FinalStop>)>,
    server: &KhiveMcpServer,
    parent: CancellationToken,
    health: HealthReporter,
) -> usize {
    let roster: Vec<&'static str> = regs.iter().map(|(r, _)| r.name).collect();
    tracing::info!(
        count = regs.len(),
        roster = ?roster,
        "daemon components: roster"
    );
    // Health rows are keyed by name, so two registrations sharing one name
    // write indistinguishable, interleaved state. Both still start — refusing
    // one would silently drop a real component — but the collision is a
    // linked-crate defect and gets an error-level line naming it.
    let mut seen: std::collections::HashSet<&'static str> = std::collections::HashSet::new();
    for name in &roster {
        if !seen.insert(name) {
            tracing::error!(
                component = name,
                "daemon components: duplicate registration name; health rows \
                 for these components will overwrite each other"
            );
        }
    }
    let count = regs.len();
    for (reg, final_stop) in regs {
        khive_runtime::track_named_background_task(
            "component_supervision",
            supervise_to_end(
                reg,
                final_stop,
                server.clone(),
                parent.child_token(),
                health.clone(),
            ),
        );
    }
    count
}

/// Supervise one component, then run its final stop once supervision has
/// ended for good, whatever ended it.
async fn supervise_to_end(
    reg: ComponentRegistration,
    final_stop: Option<FinalStop>,
    server: KhiveMcpServer,
    token: CancellationToken,
    health: HealthReporter,
) {
    supervise(reg, server, token, health).await;
    if let Some(final_stop) = final_stop {
        final_stop().await;
    }
}

/// Reserved slice of the drain window for post-grace supervisor work: the
/// task abort, the terminal health record, and drain()'s 100ms poll cadence
/// observing the exit. Per-component shutdown waits are clamped to
/// `drain_timeout() - this`, so a supervisor always finishes inside drain.
const SHUTDOWN_DRAIN_MARGIN_MS: u64 = 500;

/// Clamp a component's requested shutdown wait strictly inside the drain
/// window. A wait equal to the drain bound spends the whole window on the
/// grace wait, leaving no time for the abort, the terminal state record,
/// and drain()'s poll to observe the supervisor's exit — drain() would give
/// up with the supervisor still tracked.
fn clamped_shutdown_wait_ms(requested_ms: u64, drain_ms: u64) -> u64 {
    requested_ms.min(drain_ms.saturating_sub(SHUTDOWN_DRAIN_MARGIN_MS))
}

async fn supervise(
    reg: ComponentRegistration,
    server: KhiveMcpServer,
    token: CancellationToken,
    health: HealthReporter,
) {
    let mut restarts: u32 = 0;
    let mut backoff = Backoff::new(reg.backoff_initial_ms, reg.backoff_max_ms);
    let drain_ms = khive_runtime::daemon::drain_timeout().as_millis() as u64;
    let shutdown_wait_ms = clamped_shutdown_wait_ms(reg.shutdown_timeout_ms, drain_ms);
    if shutdown_wait_ms < reg.shutdown_timeout_ms {
        tracing::warn!(
            component = reg.name,
            requested_ms = reg.shutdown_timeout_ms,
            clamped_ms = shutdown_wait_ms,
            drain_bound_ms = drain_ms,
            "daemon component: shutdown timeout exceeds the drain bound; clamped"
        );
    }
    loop {
        health.record_start(reg.name, restarts);
        tracing::info!(
            component = reg.name,
            restart = restarts,
            "daemon component: starting"
        );
        let ctx = HostContext::new(server.clone(), token.clone(), reg.name, health.clone());
        // Invoke the factory behind an unwind boundary before spawning its
        // returned future. Argument evaluation happens before `tokio::spawn`,
        // so putting `(reg.start)(ctx)` directly in that call would let a
        // synchronous construction panic unwind the supervisor itself and
        // strand a false `Running` health row. ADR-119 makes construction
        // failure terminal rather than restartable.
        let component =
            match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| (reg.start)(ctx))) {
                Ok(component) => component,
                Err(payload) => {
                    let detail = payload
                        .downcast_ref::<&str>()
                        .map(|message| (*message).to_string())
                        .or_else(|| payload.downcast_ref::<String>().cloned())
                        .unwrap_or_else(|| "non-string panic payload".to_string());
                    let error = format!("component construction panicked: {detail}");
                    health.record_state(reg.name, ComponentState::Unhealthy, Some(error.clone()));
                    tracing::error!(
                        component = reg.name,
                        error = %error,
                        "daemon component: construction failed; terminally unhealthy"
                    );
                    return;
                }
            };
        // A separate task per run isolates panics raised while polling the
        // returned component future: they surface as JoinError here instead
        // of unwinding through the supervisor.
        let mut handle = tokio::spawn(component);

        let joined = tokio::select! {
            r = &mut handle => Some(r),
            _ = token.cancelled() => {
                match tokio::time::timeout(
                    Duration::from_millis(shutdown_wait_ms),
                    &mut handle,
                )
                .await
                {
                    Ok(r) => Some(r),
                    Err(_) => {
                        handle.abort();
                        let _ = (&mut handle).await;
                        None
                    }
                }
            }
        };

        if token.is_cancelled() {
            match &joined {
                // Ignored cancellation until the host aborted it: the wedge
                // was real, not cooperative — terminally unhealthy so a
                // frozen loop is visible post-mortem, never a clean stop.
                None => {
                    let msg = format!("aborted: ignored cancellation for {shutdown_wait_ms}ms");
                    tracing::error!(
                        component = reg.name,
                        timeout_ms = shutdown_wait_ms,
                        "daemon component: ignored cancellation past its shutdown \
                         timeout; aborted (terminally unhealthy)"
                    );
                    health.record_state(reg.name, ComponentState::Unhealthy, Some(msg));
                }
                // Cooperative stop: whatever the component returned while
                // stopping, this is a shutdown, not a failure — no budget
                // consumed.
                Some(joined) => {
                    if let Ok(Err(e)) = joined {
                        tracing::info!(component = reg.name, error = %e, "daemon component: error during shutdown (ignored)");
                    }
                    health.record_state(reg.name, ComponentState::Stopped, None);
                    tracing::info!(component = reg.name, "daemon component: stopped (shutdown)");
                }
            }
            return;
        }

        let error = match joined.expect("abort only happens on the cancelled path") {
            Ok(Ok(())) => {
                // Long-running components are not expected to finish.
                health.record_state(reg.name, ComponentState::Stopped, None);
                tracing::warn!(
                    component = reg.name,
                    "daemon component: completed cleanly outside shutdown"
                );
                return;
            }
            Ok(Err(ComponentError::Permanent(e))) => {
                health.record_state(reg.name, ComponentState::Unhealthy, Some(e.clone()));
                tracing::error!(
                    component = reg.name,
                    error = %e,
                    "daemon component: permanent failure; terminally unhealthy"
                );
                return;
            }
            Ok(Err(ComponentError::Retryable(e))) => e,
            Err(join_err) => format!("component task failed: {join_err}"),
        };

        health.record_state(reg.name, ComponentState::Degraded, Some(error.clone()));
        let out_of_budget = reg.restart != RestartClass::OnFailure || restarts >= reg.max_restarts;
        if out_of_budget {
            health.record_state(reg.name, ComponentState::Unhealthy, Some(error.clone()));
            tracing::error!(
                component = reg.name,
                error = %error,
                restarts,
                "daemon component: failure with no restart remaining; terminally unhealthy"
            );
            return;
        }

        restarts += 1;
        let delay = Duration::from_millis(backoff.delay_ms());
        tracing::warn!(
            component = reg.name,
            error = %error,
            restart = restarts,
            backoff_ms = delay.as_millis() as u64,
            "daemon component: retryable failure; restarting after backoff"
        );
        tokio::select! {
            _ = tokio::time::sleep(delay) => {}
            _ = token.cancelled() => {
                health.record_state(reg.name, ComponentState::Stopped, None);
                tracing::info!(component = reg.name, "daemon component: stopped during backoff (shutdown)");
                return;
            }
        }
        backoff.advance();
    }
}

#[cfg(all(test, any(feature = "channel-email", feature = "channel-telegram")))]
#[path = "components_outbox_tests.rs"]
mod outbox_tests;

#[cfg(all(test, feature = "pack-blob", feature = "pack-schedule"))]
#[path = "components_tests.rs"]
mod tests;

#[cfg(test)]
mod resident_tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    fn registration(name: &'static str) -> ResidentComponentRegistration {
        ResidentComponentRegistration::new(name, |_, _| Box::pin(async { Ok(()) }))
    }

    #[test]
    fn resident_names_cannot_replace_host_or_caller_health_rows() {
        for name in [
            "",
            "two words",
            "schedule-tick",
            "blob-upload-sweep",
            "email-outbound",
            "telegram-outbound",
        ] {
            assert!(
                validate_resident_components(&[registration(name)]).is_err(),
                "invalid or reserved resident name must be refused: {name:?}"
            );
        }
        assert!(validate_resident_components(&[
            registration("stand-in"),
            registration("stand-in")
        ])
        .is_err());
        validate_resident_components(&[registration("stand-in"), registration("other")]).unwrap();
    }

    #[tokio::test]
    #[serial_test::serial(config_ledger)]
    async fn captured_resident_restarts_with_the_same_registry_and_joins_on_cancel() {
        let runtime = khive_runtime::KhiveRuntime::new(khive_runtime::RuntimeConfig {
            db_path: None,
            packs: vec!["kg".into()],
            brain_profile: None,
            ..khive_runtime::RuntimeConfig::no_embeddings()
        })
        .expect("resident runtime");
        let server = KhiveMcpServer::new(runtime).expect("resident server");
        let channels = Arc::new(khive_channel::ChannelRegistry::new());
        let expected = channels.clone();
        let starts = Arc::new(AtomicU32::new(0));
        let completed = Arc::new(AtomicU32::new(0));
        let starts_in_factory = starts.clone();
        let completed_in_factory = completed.clone();
        let (started_tx, mut started_rx) = tokio::sync::mpsc::unbounded_channel();
        let mut resident =
            ResidentComponentRegistration::new("captured-resident", move |ctx, actual| {
                let attempt = starts_in_factory.fetch_add(1, Ordering::SeqCst);
                let completion = completed_in_factory.clone();
                started_tx
                    .send(Arc::ptr_eq(&actual, &expected))
                    .expect("started receiver");
                Box::pin(async move {
                    if attempt == 0 {
                        return Err(ComponentError::Retryable("one transient failure".into()));
                    }
                    ctx.heartbeat();
                    ctx.cancellation().cancelled().await;
                    completion.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                })
            });
        resident.max_restarts = 1;
        resident.backoff_initial_ms = 1;
        resident.backoff_max_ms = 1;
        let cancellation = CancellationToken::new();
        let health = HealthReporter::default();
        let supervisor = tokio::spawn(supervise(
            resident.bind(channels, None).0,
            server,
            cancellation.clone(),
            health.clone(),
        ));
        for _ in 0..2 {
            assert_eq!(
                tokio::time::timeout(Duration::from_secs(2), started_rx.recv())
                    .await
                    .expect("resident start"),
                Some(true),
                "every resident attempt must receive the host's exact shared registry"
            );
        }
        cancellation.cancel();
        tokio::time::timeout(Duration::from_secs(2), supervisor)
            .await
            .expect("supervisor joins")
            .expect("supervisor succeeds");
        assert_eq!(
            starts.load(Ordering::SeqCst),
            2,
            "retry budget must reuse the captured factory"
        );
        assert_eq!(
            completed.load(Ordering::SeqCst),
            1,
            "cancellation must join the resident's cooperative cleanup"
        );
        let status = health.status("captured-resident").expect("resident health");
        assert_eq!(status.state, ComponentState::Stopped);
        assert_eq!(status.restart_count, 1);
        assert!(status.last_heartbeat.is_some());
    }

    fn enrollment() -> khive_runtime::comm_recipient::RecipientEnrollment {
        khive_runtime::comm_recipient::RecipientEnrollment {
            realm: "example".into(),
            agent_id: uuid::Uuid::new_v4().to_string(),
            device_id: uuid::Uuid::new_v4(),
            key_epoch: 1,
        }
    }

    fn ingress_registration(
        name: &'static str,
        kind: &str,
        slug: &str,
    ) -> ResidentComponentRegistration {
        ResidentComponentRegistration::with_recipient_ingress(
            name,
            kind,
            slug,
            |_| Ok(enrollment()),
            |_, _, _| Box::pin(async { Ok(()) }),
        )
    }

    /// A server over one runtime. With `claim`, the host claims the runtime's
    /// ingress authority before the server loads packs, as
    /// `run_with_registrations` does for a resident with recipient ingress.
    fn server_with(
        packs: &[&str],
        actor: Option<&str>,
        claim: bool,
        configure: impl FnOnce(&mut khive_runtime::RuntimeConfig),
    ) -> (khive_runtime::KhiveRuntime, KhiveMcpServer) {
        let mut config = khive_runtime::RuntimeConfig {
            db_path: None,
            packs: packs.iter().map(|pack| pack.to_string()).collect(),
            brain_profile: None,
            actor_id: actor.map(str::to_owned),
            ..khive_runtime::RuntimeConfig::no_embeddings()
        };
        configure(&mut config);
        let runtime = khive_runtime::KhiveRuntime::new(config).expect("ingress runtime");
        let host = if claim {
            RecipientIngressHost::claim(&runtime)
        } else {
            None
        };
        let server = KhiveMcpServer::new(runtime.clone())
            .expect("ingress server")
            .with_recipient_ingress(host);
        (runtime, server)
    }

    fn context(server: &KhiveMcpServer, name: &'static str) -> HostContext {
        HostContext::new(
            server.clone(),
            CancellationToken::new(),
            name,
            HealthReporter::default(),
        )
    }

    fn ticket(
        enrolled: &khive_runtime::comm_recipient::RecipientEnrollment,
    ) -> khive_channel::InboundReceiptTicket {
        khive_channel::InboundReceiptTicket::new(
            khive_channel::DeliveryReceiptBinding {
                protocol_version: 1,
                logical_message_id: uuid::Uuid::new_v4(),
                sender_agent_id: uuid::Uuid::new_v4().to_string(),
                recipient_agent_id: enrolled.agent_id.clone(),
                recipient_device_id: enrolled.device_id,
                recipient_key_epoch: enrolled.key_epoch,
                contact_generation: 1,
                delivery_attempt_id: uuid::Uuid::new_v4(),
            },
            1,
        )
    }

    fn message() -> khive_runtime::comm_recipient::VerifiedInboundContent {
        khive_runtime::comm_recipient::VerifiedInboundContent::message(
            "hello",
            None,
            None,
            None,
            None,
            "2026-09-01T12:34:56Z",
        )
    }

    #[test]
    fn two_residents_cannot_register_ingress_for_one_channel() {
        assert!(validate_resident_components(&[
            ingress_registration("first", "khive", "device"),
            ingress_registration("second", "khive", "device"),
        ])
        .is_err());
        for (kind, slug) in [("", "device"), ("khive", ""), ("khive", "dev ice")] {
            assert!(
                validate_resident_components(&[ingress_registration("first", kind, slug)]).is_err(),
                "{kind:?}/{slug:?}"
            );
        }
        validate_resident_components(&[
            ingress_registration("first", "khive", "device"),
            ingress_registration("second", "khive", "other"),
            registration("plain"),
        ])
        .unwrap();
    }

    /// The handle reaches a resident as its start's argument, never through
    /// the host context.
    #[test]
    fn the_host_context_names_no_ingress_type() {
        let source = include_str!("components.rs");
        let start = source
            .find("pub struct HostContext {")
            .expect("HostContext definition");
        let end = start
            + source[start..]
                .find("\n}\n")
                .expect("end of the definition");
        let definition = &source[start..end];
        assert!(
            !definition.to_lowercase().contains("ingress"),
            "{definition}"
        );
    }

    #[tokio::test]
    #[serial_test::serial(config_ledger)]
    async fn only_a_host_that_claims_before_pack_loading_holds_the_ingress_authority() {
        let (runtime, server) =
            server_with(&["kg", "comm"], Some("lambda:receiver"), false, |_| {});
        assert!(server.recipient_ingress_host().is_none());
        assert!(server.recipient_ingress_runtime().is_none());
        assert!(
            runtime.claim_ingress_authority().is_err(),
            "pack loading seals the runtime"
        );

        let (runtime, server) = server_with(&["kg", "comm"], Some("lambda:receiver"), true, |_| {});
        assert!(server.recipient_ingress_host().is_some());
        assert!(server.recipient_ingress_runtime().is_some());
        assert!(runtime.claim_ingress_authority().is_err());
    }

    /// Every start, the first and each supervised restart, gets a new handle
    /// by value and the earlier one refuses; after shutdown the channel is no
    /// longer registered.
    #[tokio::test]
    #[serial_test::serial(config_ledger)]
    async fn each_start_registers_again_and_shutdown_ends_the_registration() {
        let (_, server) = server_with(&["kg", "comm"], Some("lambda:receiver"), true, |_| {});
        let enrolled = enrollment();
        let in_enrollment = enrolled.clone();
        let starts = Arc::new(AtomicU32::new(0));
        let in_factory = starts.clone();
        let (handle_tx, mut handle_rx) = tokio::sync::mpsc::unbounded_channel();
        let mut resident = ResidentComponentRegistration::with_recipient_ingress(
            "ingress-restart",
            "khive",
            "device",
            move |_| Ok(in_enrollment.clone()),
            move |context, _, handle| {
                let attempt = in_factory.fetch_add(1, Ordering::SeqCst);
                handle_tx.send(handle).expect("handle receiver");
                Box::pin(async move {
                    if attempt == 0 {
                        return Err(ComponentError::Retryable("one transient failure".into()));
                    }
                    context.cancellation().cancelled().await;
                    Ok(())
                })
            },
        );
        resident.backoff_initial_ms = 1;
        resident.backoff_max_ms = 1;
        let (registration, final_stop) = resident.bind(
            Arc::new(khive_channel::ChannelRegistry::new()),
            server.recipient_ingress_host(),
        );
        let cancellation = CancellationToken::new();
        let supervisor = tokio::spawn(supervise_to_end(
            registration,
            final_stop,
            server.clone(),
            cancellation.clone(),
            HealthReporter::default(),
        ));
        let first = tokio::time::timeout(Duration::from_secs(5), handle_rx.recv())
            .await
            .expect("first start")
            .expect("first handle");
        let second = tokio::time::timeout(Duration::from_secs(5), handle_rx.recv())
            .await
            .expect("restart")
            .expect("second handle");

        let runtime = server.recipient_ingress_runtime().expect("ingress runtime");
        let stale = runtime
            .ingest_verified_recipient(&first, ticket(&enrolled), message(), Vec::new())
            .await
            .expect_err("the first start's handle refuses after the restart");
        assert!(
            stale.to_string().contains("no longer registered"),
            "{stale}"
        );
        let committed = runtime
            .ingest_verified_recipient(&second, ticket(&enrolled), message(), Vec::new())
            .await
            .expect("the restarted resident's handle commits");
        assert!(committed.created);
        assert_eq!(second.actor(), "lambda:receiver");
        assert_eq!(second.namespace(), server.default_namespace());

        cancellation.cancel();
        tokio::time::timeout(Duration::from_secs(5), supervisor)
            .await
            .expect("supervisor joins")
            .expect("supervisor succeeds");
        let after = runtime
            .ingest_verified_recipient(&second, ticket(&enrolled), message(), Vec::new())
            .await
            .expect_err("no ingest for the channel after shutdown");
        assert!(
            after.to_string().contains("no longer registered"),
            "{after}"
        );
        assert_eq!(starts.load(Ordering::SeqCst), 2);
    }

    /// Enrollment reads the component's configuration value, and a value
    /// naming a namespace or an actor changes nothing: the handle carries the
    /// host's resolved actor and write namespace.
    #[tokio::test]
    #[serial_test::serial(config_ledger)]
    async fn the_actor_and_namespace_come_from_the_host_not_the_configuration() {
        let agent_id = uuid::Uuid::new_v4().to_string();
        let device_id = uuid::Uuid::new_v4();
        let value: toml::Table = format!(
            "realm = \"example\"\nagent_id = \"{agent_id}\"\ndevice_id = \"{device_id}\"\n\
             key_epoch = 3\nnamespace = \"elsewhere\"\nactor = \"lambda:other\"\n"
        )
        .parse()
        .expect("channel value");
        let (_, server) = server_with(&["kg", "comm"], Some("lambda:receiver"), true, |config| {
            config
                .channel
                .insert("ingress-config".into(), toml::Value::Table(value));
        });
        let (handle_tx, mut handle_rx) = tokio::sync::mpsc::unbounded_channel();
        let resident = ResidentComponentRegistration::with_recipient_ingress(
            "ingress-config",
            "khive",
            "device",
            |value| {
                let invalid = |reason: String| khive_runtime::RuntimeError::InvalidInput(reason);
                let value = value.ok_or_else(|| invalid("no configuration".into()))?;
                let text = |key: &str| {
                    value
                        .get(key)
                        .and_then(toml::Value::as_str)
                        .map(str::to_owned)
                        .ok_or_else(|| invalid(format!("missing {key}")))
                };
                Ok(khive_runtime::comm_recipient::RecipientEnrollment {
                    realm: text("realm")?,
                    agent_id: text("agent_id")?,
                    device_id: text("device_id")?
                        .parse()
                        .map_err(|error: uuid::Error| invalid(error.to_string()))?,
                    key_epoch: value
                        .get("key_epoch")
                        .and_then(toml::Value::as_integer)
                        .and_then(|epoch| u64::try_from(epoch).ok())
                        .ok_or_else(|| invalid("missing key_epoch".into()))?,
                })
            },
            move |_, _, handle| {
                handle_tx.send(handle).expect("handle receiver");
                Box::pin(async { Ok(()) })
            },
        );
        let (registration, _) = resident.bind(
            Arc::new(khive_channel::ChannelRegistry::new()),
            server.recipient_ingress_host(),
        );
        (registration.start)(context(&server, "ingress-config"))
            .await
            .expect("resident start");
        let handle = handle_rx.recv().await.expect("handle");
        assert_eq!(handle.enrollment().agent_id, agent_id);
        assert_eq!(handle.enrollment().device_id, device_id);
        assert_eq!(handle.enrollment().key_epoch, 3);
        assert_eq!(handle.actor(), "lambda:receiver");
        assert_eq!(handle.namespace(), server.default_namespace());
        assert_ne!(handle.namespace(), "elsewhere");
        let enrolled = handle.enrollment().clone();
        let committed = server
            .recipient_ingress_runtime()
            .expect("ingress runtime")
            .ingest_verified_recipient(&handle, ticket(&enrolled), message(), Vec::new())
            .await
            .expect("commit under the host's namespace");
        assert!(committed.created);
    }

    /// A server without the authority, a host without an actor, an enrollment
    /// error and a validator rejection each leave the resident unstarted and
    /// permanently failed, naming it, its channel and the reason, with nothing
    /// registered.
    #[tokio::test]
    #[serial_test::serial(config_ledger)]
    async fn an_ingress_resident_that_cannot_register_does_not_start() {
        let started = Arc::new(AtomicU32::new(0));
        let resident = |started: Arc<AtomicU32>, enrolls: bool| {
            ResidentComponentRegistration::with_recipient_ingress(
                "ingress-refused",
                "khive",
                "device",
                move |_| {
                    if enrolls {
                        Ok(enrollment())
                    } else {
                        Err(khive_runtime::RuntimeError::InvalidInput(
                            "no enrolled recipient".into(),
                        ))
                    }
                },
                move |_, _, _| {
                    started.fetch_add(1, Ordering::SeqCst);
                    Box::pin(async { Ok(()) })
                },
            )
        };
        let rejecting = |config: &mut khive_runtime::RuntimeConfig| {
            config
                .channel_config_validators
                .register(
                    "ingress-refused",
                    Arc::new(|_| {
                        Err(khive_runtime::RuntimeError::InvalidInput(
                            "rejected by its validator".into(),
                        ))
                    }),
                )
                .expect("validator");
        };
        let cases = [
            (
                server_with(&["kg", "comm"], Some("lambda:receiver"), false, |_| {}).1,
                true,
                "no recipient-ingress authority",
            ),
            (
                server_with(&["kg", "comm"], None, true, |_| {}).1,
                true,
                "no resolved actor",
            ),
            (
                server_with(&["kg", "comm"], Some("lambda:receiver"), true, |_| {}).1,
                false,
                "no enrolled recipient",
            ),
            // The comm pack runs every component validator when it activates,
            // so a rejecting validator reaches a start only on a runtime that
            // loads no comm pack.
            (
                server_with(&["kg"], Some("lambda:receiver"), true, rejecting).1,
                true,
                "rejected by its validator",
            ),
        ];
        for (server, enrolls, reason) in cases {
            let (registration, _) = resident(started.clone(), enrolls).bind(
                Arc::new(khive_channel::ChannelRegistry::new()),
                server.recipient_ingress_host(),
            );
            let health = HealthReporter::default();
            tokio::time::timeout(
                Duration::from_secs(5),
                supervise(
                    registration,
                    server.clone(),
                    CancellationToken::new(),
                    health.clone(),
                ),
            )
            .await
            .expect("a permanent failure ends supervision");
            let status = health.status("ingress-refused").expect("health row");
            assert_eq!(status.state, ComponentState::Unhealthy, "{reason}");
            let error = status.last_error.expect("failure reason");
            for part in ["\"ingress-refused\"", "(khive, device)", reason] {
                assert!(error.contains(part), "{part:?} missing from: {error}");
            }
            if let Some(host) = server.recipient_ingress_host() {
                assert!(
                    !host
                        .runtime
                        .unregister_recipient_ingress(&host.authority, "khive", "device")
                        .await
                        .unwrap(),
                    "nothing was registered: {reason}"
                );
            }
        }
        assert_eq!(started.load(Ordering::SeqCst), 0);
    }
}
