//! Scheduled event drain — `kkernel exec --pending-events` (one-shot) and the
//! daemon-resident tick (ADR-106, [`schedule_tick_loop`]).
//!
//! Scans all `scheduled_event` notes with `status="pending"` whose `trigger_at`
//! is at or before now, dispatches scheduled actions or delivers reminders to
//! their creating actors through `comm.send`, and durably records each action
//! outcome before finalizing the event lifecycle. Successful one-shots become
//! `"fired"`; failed one-shots retry only when the domain outcome permits it;
//! named repeats advance to their next occurrence. The default skip policy
//! uses the configured grace window; explicit catch_up_once rows select one
//! latest occurrence within their stored bound, per the missed-event policy below.
//!
//! Full design rationale (module placement, invocation-mode tradeoffs,
//! namespace-isolation and missed-event-policy background) lives in
//! `crates/khive-mcp/docs/pending-events.md`; the drain's API-level contract
//! rationale (the `rt`/`server` pair) lives in
//! `crates/khive-mcp/docs/api/pending-events.md`.
//!
//! ## Invocation modes
//!
//! - **One-shot** (`kkernel exec --pending-events`, cron-friendly): call
//!   [`run_pending_events`] directly.
//! - **Daemon-resident tick** (ADR-106): [`schedule_tick_loop`] calls
//!   [`run_pending_events_on`] on a fixed interval for the lifetime of the
//!   warm `khived` daemon process. Running both an external cron entry and
//!   the daemon tick at once is safe: the drain's `pending -> firing` CAS
//!   claim (`claim_pending_event`) makes concurrent or overlapping
//!   invocations harmless by construction — at most one caller ever wins a
//!   given row.
//!
//! ## Namespace isolation
//!
//! Scheduled payloads fire in the event namespace, injected as each action's
//! `namespace=` parameter. Reminder delivery uses the default mailbox path and
//! `local` gate namespace; its claims and receipts still belong to the event
//! namespace. Replay derives its actor from an immutable, target-bound provenance
//! event written by the schedule handler. The `created_by_actor` note metadata
//! is never an authorization source. A
//! generic legacy row without provenance fails closed instead of inheriting
//! daemon authority.
//!
//! ## Repeat advancement
//!
//! One parser, `khive_pack_schedule::repeat`, decides what a `repeat` value
//! means for creation and for this executor:
//! - `"daily"`   → `trigger_at + 1 day`
//! - `"weekly"`  → `trigger_at + 7 days`
//! - `"monthly"` → `repeat_anchor` plus n calendar months, clamped per month
//! - `"every:<N><s|m|h|d>"` → `trigger_at + N units`
//! - a five-field cron expression → the next match after `trigger_at`, in UTC
//!
//! Unsupported repeat expressions are rejected at schedule creation and fail
//! closed for legacy rows rather than silently degrading to one-shot delivery.
//!
//! ## Missed-event policy (ADR-106 amendment)
//!
//! An event is "missed" when discovered overdue by more than
//! `KHIVE_FIRE_GRACE_SECS` (default 300s). A missed event is **never
//! dispatched** — it is marked `status="missed"` with `missed_at` stamped and
//! `fired_at` left null. A missed *repeating* event is re-armed at the next
//! occurrence strictly after now rather than firing a catch-up burst. The
//! creator-identity fence runs first for generic actions: an unattributed
//! legacy row becomes `failed`, not `missed`, even when stale.
//!
//! Explicit `catch_up_once` uses its required `max_lateness` instead of the
//! global grace window. It selects only the latest due occurrence, records a
//! version-2 receipt naming that occurrence and the raw source trigger, and
//! advances repeats past the finalization time. Earlier occurrences never
//! dispatch separately. Version-1 receipts keep their original interpretation.

use anyhow::Result;
use khive_pack_schedule::pending_events::run_pending_events_with_replay;
use khive_runtime::{KhiveRuntime, Namespace};

use crate::server::KhiveMcpServer;

pub use khive_pack_schedule::pending_events::{print_summary, DrainSummary};

mod replay;

/// One-shot drain: fire all pending, due scheduled events.
///
/// - Scans for `scheduled_event` notes with `status="pending"` and
///   `trigger_at <= now`.
/// - Dispatches the stored action DSL or reminder inbox delivery in the event's namespace.
/// - Persists a claim-bound dispatch receipt before lifecycle finalization.
/// - Marks successful one-shots `"fired"`; failed one-shots return to
///   `"pending"` for a later pass.
/// - For repeating events with named aliases (`"daily"` / `"weekly"` /
///   `"monthly"`), resets status to `"pending"` and advances `trigger_at`.
///   Unsupported recurrence is rejected at creation and fails closed for
///   legacy rows (see module-level documentation).
///
/// Per-event failures accumulate in the returned [`DrainSummary`] without
/// aborting the drain.
pub async fn run_pending_events(
    db: Option<&str>,
    namespace: &str,
    verbose: bool,
) -> Result<DrainSummary> {
    run_pending_events_with_config(db, None, namespace, verbose).await
}

/// One-shot drain with an explicit configuration-file selection.
///
/// This is the `kkernel exec --pending-events --config …` entrypoint. The
/// compatibility wrapper above retains the original discovery behavior for
/// callers that do not carry a config path.
pub async fn run_pending_events_with_config(
    db: Option<&str>,
    config: Option<&std::path::Path>,
    namespace: &str,
    verbose: bool,
) -> Result<DrainSummary> {
    // Resolves through the same multi-backend-aware construction the daemon
    // boot path uses, with the namespace marked explicit but NOT an actor
    // override — `namespace_explicit: true, actor_explicit: false` — so a
    // `"local"`-resolved default namespace still falls through to the
    // project-configured actor. See "Server construction: explicit namespace,
    // implicit actor" in `crates/khive-mcp/docs/pending-events.md`.
    let ns = Namespace::parse(namespace)
        .map_err(|e| anyhow::anyhow!("pending-events: invalid namespace {namespace:?}: {e}"))?;
    let args = crate::args::Args {
        db: db.map(str::to_string),
        actor: None,
        namespace: None,
        no_embed: false,
        pack: Vec::new(),
        catalog_verbosity: crate::args::CatalogVerbosity::Full,
        config: config.map(std::path::Path::to_path_buf),
        config_discovered: false,
        daemon: false,
        read_only: false,
        lifetime: None,
        idle_timeout_secs: None,
        transport: None,
        bind: None,
        brain_profile: None,
        resumed_generation: None,
    };
    // A `DatabaseOverrideConflict` raised by the builder must pass through
    // unchanged so `kkernel exec`'s caller receives it as the top-level error
    // and `db_override_refusal_envelope`'s `downcast_ref` recognizes it,
    // emitting the documented JSON refusal envelope. Every other build
    // failure keeps the generic "pending-events: build server" provenance.
    let (server, schedule_rt) =
        match crate::serve::build_server_with_explicit_namespace(&args, ns, true, false).await {
            Ok(built) => built,
            Err(error) => {
                if error
                    .downcast_ref::<crate::serve::DatabaseOverrideConflict>()
                    .is_some()
                {
                    return Err(error);
                }
                return Err(error.context("pending-events: build server"));
            }
        };
    tracing::info!(target: "khive.boot", "{}", crate::serve::resolved_actor_disclosure(server.actor_id()));
    let rt = schedule_rt.ok_or_else(|| {
        anyhow::anyhow!(
            "pending-events: resolved pack set does not include \"schedule\"; nothing to drain"
        )
    })?;
    run_pending_events_on(&rt, &server, verbose).await
}

/// One-shot drain against an already-constructed [`KhiveRuntime`] +
/// [`KhiveMcpServer`] pair (ADR-106).
///
/// The caller supplies an already-resolved, already-validated pair — both by
/// reference — so the drain's storage target, actor identity, and pack set
/// are always identical to the server it is ticking for. `rt` and `server`
/// serve two different roles that must NOT be collapsed into one: `rt` is
/// the **schedule pack's own runtime** (the shared schedule drain
/// reads and CAS-writes `scheduled_event` notes directly through it) while
/// `server` is the **daemon's live, fully-wired `KhiveMcpServer`**, used
/// only for `dispatch_action` (replaying a stored action's DSL) — building a
/// second server from `rt` alone would misroute replayed actions in a
/// multi-backend deployment. See
/// `crates/khive-mcp/docs/api/pending-events.md` for the full rationale.
pub async fn run_pending_events_on(
    rt: &KhiveRuntime,
    server: &KhiveMcpServer,
    verbose: bool,
) -> Result<DrainSummary> {
    run_pending_events_with_replay(rt, server, verbose).await
}

/// Default interval between daemon-resident schedule ticks, in seconds.
/// Matches the cadence the module doc already documents for the external-cron
/// invocation (`* * * * * kkernel exec --pending-events` is minute-grain;
/// 60s is the same order of magnitude for the in-daemon tick).
const DEFAULT_TICK_INTERVAL_SECS: u64 = 60;

/// Resolve the daemon tick interval from `KHIVE_SCHEDULE_TICK_SECS`, falling
/// back to `DEFAULT_TICK_INTERVAL_SECS` (60s) when unset or not a positive
/// integer.
pub fn tick_interval_from_env() -> std::time::Duration {
    let secs = std::env::var("KHIVE_SCHEDULE_TICK_SECS")
        .ok()
        .and_then(|s| s.parse::<u64>().ok())
        .filter(|&s| s > 0)
        .unwrap_or(DEFAULT_TICK_INTERVAL_SECS);
    std::time::Duration::from_secs(secs)
}

/// Daemon-resident periodic drain loop (ADR-106).
///
/// Runs [`run_pending_events_on`] on `interval` for as long as the daemon
/// process lives; only the daemon role spawns this loop. `rt` MUST be the
/// daemon's own already-resolved runtime handle for the `"schedule"` pack.
/// The host context carries the daemon's live [`KhiveMcpServer`] — never a
/// freshly reconstructed server — or replayed actions can silently dispatch
/// against the wrong backend. Ticks on a fixed interval with
/// `Skip`-missed-tick behavior so a long drain cannot make the loop drift
/// behind. Drain-level failures are retryable component failures; individual
/// event failures remain part of a successful drain summary and do not spend
/// the supervisor's restart budget.
/// See `crates/khive-mcp/docs/api/pending-events.md` for the full rationale.
pub async fn schedule_tick_loop(
    rt: KhiveRuntime,
    ctx: crate::components::HostContext,
    interval: std::time::Duration,
) -> Result<(), crate::components::ComponentError> {
    let mut ticker = tokio::time::interval_at(tokio::time::Instant::now() + interval, interval);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            _ = ctx.cancellation().cancelled() => return Ok(()),
            _ = ticker.tick() => {}
        }
        ctx.server().record_schedule_ticker_tick();
        match run_pending_events_on(&rt, ctx.server(), false).await {
            Ok(summary) => {
                ctx.heartbeat();
                if summary.fired > 0
                    || summary.advanced > 0
                    || summary.failed > 0
                    || !summary.missed.is_empty()
                {
                    tracing::info!(
                        scanned = summary.scanned,
                        invoked = summary.invoked,
                        outcomes_persisted = summary.outcomes_persisted,
                        finalized = summary.finalized,
                        fired = summary.fired,
                        advanced = summary.advanced,
                        retry_pending = summary.retry_pending,
                        indeterminate = summary.indeterminate,
                        missed = summary.missed.len(),
                        failed = summary.failed,
                        reclaimed = summary.reclaimed,
                        "schedule tick: drain pass complete"
                    );
                }
            }
            Err(e) => {
                return Err(crate::components::ComponentError::Retryable(format!(
                    "schedule drain pass failed: {e}"
                )));
            }
        }
    }
}

#[cfg(test)]
#[path = "pending_events/replay_tests.rs"]
mod replay_tests;

#[cfg(test)]
#[path = "pending_events_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "pending_events/reminder_namespace_tests.rs"]
mod reminder_namespace_tests;
