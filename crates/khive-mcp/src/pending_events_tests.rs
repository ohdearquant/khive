use super::*;
use chrono::{DateTime, Utc};
use khive_runtime::RuntimeConfig;
use serde_json::Value;
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;

use crate::tools::request::RequestParams;

fn tmp_db() -> (TempDir, String) {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("khive-test.db");
    let path = path.to_str().expect("utf8 path").to_string();
    (dir, path)
}

async fn make_rt(db_path: &str) -> KhiveRuntime {
    make_rt_with_actor(db_path, None).await
}

async fn make_rt_with_actor(db_path: &str, actor_id: Option<&str>) -> KhiveRuntime {
    let cfg = RuntimeConfig {
        db_path: Some(std::path::PathBuf::from(db_path)),
        default_namespace: Namespace::parse("local").unwrap(),
        embedding_model: None,
        additional_embedding_models: vec![],
        actor_id: actor_id.map(str::to_string),
        // Pin the pack list explicitly rather than inheriting `KHIVE_PACKS`
        // from the ambient environment: these tests drive schedule.remind
        // / schedule.cancel through the drain path and assert delivery
        // lands in the creator's comm inbox.
        packs: vec!["kg".to_string(), "schedule".to_string(), "comm".to_string()],
        ..Default::default()
    };
    KhiveRuntime::new(cfg).expect("runtime")
}

async fn agenda_ticker_last_tick_at(server: &KhiveMcpServer) -> Option<DateTime<Utc>> {
    let response = server
        .dispatch_request_local(RequestParams {
            plan: None,
            ops: "schedule.agenda()".to_string(),
            presentation: Some("verbose".to_string()),
            presentation_per_op: None,
            save_to: None,
            format: None,
            format_per_op: None,
            request_id: None,
        })
        .await
        .expect("agenda dispatch");
    let envelope: Value = serde_json::from_str(&response).expect("agenda response JSON");
    assert_eq!(envelope["results"][0]["ok"], true, "{envelope:?}");
    envelope["results"][0]["result"]["ticker"]["last_tick_at"]
        .as_str()
        .map(|timestamp| {
            timestamp
                .parse::<DateTime<Utc>>()
                .expect("last_tick_at is RFC 3339")
        })
}

async fn wait_for_agenda_tick_after(
    server: &KhiveMcpServer,
    after: Option<DateTime<Utc>>,
) -> DateTime<Utc> {
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        loop {
            if let Some(tick) = agenda_ticker_last_tick_at(server).await {
                if after.as_ref().is_none_or(|prior| tick > *prior) {
                    return tick;
                }
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("schedule ticker heartbeat did not advance")
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn quiet_schedule_tick_loop_surfaces_an_advancing_then_stale_heartbeat() {
    let (_file, db_path) = tmp_db();
    let rt = make_rt(&db_path).await;
    let server = KhiveMcpServer::new(rt.clone()).expect("server");
    assert_eq!(agenda_ticker_last_tick_at(&server).await, None);

    let interval = std::time::Duration::from_millis(15);
    let cancellation = CancellationToken::new();
    let health = crate::components::HealthReporter::default();
    let ctx = crate::components::HostContext::new(
        server.clone(),
        cancellation.clone(),
        "schedule-tick",
        health.clone(),
    );
    let task = tokio::spawn(schedule_tick_loop(rt, ctx, interval));
    let first = wait_for_agenda_tick_after(&server, None).await;
    let second = wait_for_agenda_tick_after(&server, Some(first)).await;
    assert!(second > first);
    assert!(
        health
            .status("schedule-tick")
            .and_then(|status| status.last_heartbeat)
            .is_some(),
        "a successful quiet drain must heartbeat through component health"
    );

    cancellation.cancel();
    task.await
        .expect("tick task joins")
        .expect("cooperative cancellation is a clean stop");
    let stopped_at = agenda_ticker_last_tick_at(&server)
        .await
        .expect("the loop recorded at least two ticks before stopping");
    assert!(stopped_at >= second);
    tokio::time::sleep(interval.saturating_mul(2)).await;
    assert_eq!(
        agenda_ticker_last_tick_at(&server).await,
        Some(stopped_at),
        "a stopped loop must leave a stale timestamp, not fabricate liveness"
    );
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn schedule_ticker_heartbeat_is_process_local_and_missing_without_a_loop() {
    let (_file, db_path) = tmp_db();
    let rt = make_rt(&db_path).await;
    let server = KhiveMcpServer::new(rt).expect("server");
    assert_eq!(agenda_ticker_last_tick_at(&server).await, None);

    server.record_schedule_ticker_tick();
    assert!(agenda_ticker_last_tick_at(&server).await.is_some());

    let replacement_rt = make_rt(&db_path).await;
    let replacement = KhiveMcpServer::new(replacement_rt).expect("replacement server");
    assert_eq!(
        agenda_ticker_last_tick_at(&replacement).await,
        None,
        "a replacement process must not inherit its predecessor's heartbeat"
    );
}

// `run_pending_events`'s wrapper seam must not misread a default
// namespace as an explicit actor override. These tests exercise the real
// config-discovery path (process cwd / `HOME`); the helpers below mirror
// `serve_tests.rs`'s own equivalents, kept local since they are test-only.

/// RAII guard: redirects process cwd and `HOME` to isolated locations so
/// the real machine's global `~/.khive/config.toml` never leaks into a
/// test. Restores both on drop, even on panic/unwind.
struct SeatEnv {
    original_cwd: std::path::PathBuf,
    original_home: Option<std::ffi::OsString>,
    _isolated_home: tempfile::TempDir,
}

impl SeatEnv {
    fn enter(project_root: &std::path::Path) -> Self {
        let original_cwd = std::env::current_dir().expect("read cwd");
        let original_home = std::env::var_os("HOME");
        let isolated_home = tempfile::tempdir().expect("isolated HOME tempdir");
        std::env::set_current_dir(project_root).expect("chdir into seat project root");
        std::env::set_var("HOME", isolated_home.path());
        Self {
            original_cwd,
            original_home,
            _isolated_home: isolated_home,
        }
    }
}

impl Drop for SeatEnv {
    fn drop(&mut self) {
        let _ = std::env::set_current_dir(&self.original_cwd);
        match &self.original_home {
            Some(h) => std::env::set_var("HOME", h),
            None => std::env::remove_var("HOME"),
        }
    }
}

/// Write a project-local `.khive/config.toml` declaring `[actor] id`.
fn write_project_actor_config(project_root: &std::path::Path, actor_id: &str) {
    std::fs::create_dir_all(project_root.join(".khive")).expect("mkdir .khive");
    std::fs::write(
        project_root.join(".khive/config.toml"),
        format!("[actor]\nid = \"{actor_id}\"\n"),
    )
    .expect("write project actor config");
}

/// Regression: a `DatabaseOverrideConflict` raised by the builder must
/// leave `run_pending_events_with_config` as the top-level error so
/// `kkernel exec`'s refusal-envelope downcast recognizes it.
#[tokio::test]
#[serial_test::serial]
#[serial_test::serial(config_ledger)]
async fn run_pending_events_keeps_db_override_conflict_top_level() {
    if crate::test_isolation::rerun_with_private_home() {
        return;
    }

    std::env::remove_var("KHIVE_DB");
    std::env::remove_var("KHIVE_PACKS");
    std::env::remove_var("KHIVE_REQUIRE_ATTRIBUTED_ACTOR");

    let seat_dir = tempfile::tempdir().expect("seat tempdir");
    let _seat_env = SeatEnv::enter(seat_dir.path());
    let config_dir = tempfile::tempdir().expect("config tempdir");
    let config_path = config_dir.path().join("backends.toml");
    std::fs::write(
        &config_path,
        "[[backends]]\nname = \"main\"\n\n[[backends]]\nname = \"sessions\"\n",
    )
    .expect("write multi-backend config");

    let error = run_pending_events_with_config(
        Some("/tmp/definitely-not-the-main.db"),
        Some(&config_path),
        "local",
        false,
    )
    .await
    .expect_err("a divergent concrete --db override must be refused");

    assert!(
        error
            .downcast_ref::<crate::serve::DatabaseOverrideConflict>()
            .is_some(),
        "the conflict must remain the top-level error for the refusal envelope: {error:?}"
    );
    assert!(
        crate::serve::db_override_refusal_envelope(&error).is_some(),
        "the documented JSON refusal envelope must be derivable: {error:?}"
    );
}

/// Sibling regression for the provenance half of the same seam: build
/// failures that are NOT the typed conflict keep the generic
/// "pending-events: build server" context (an invalid explicit config
/// surfaces as `config error: ...` underneath).
#[tokio::test]
#[serial_test::serial]
#[serial_test::serial(config_ledger)]
async fn run_pending_events_wraps_non_conflict_build_errors_with_context() {
    if crate::test_isolation::rerun_with_private_home() {
        return;
    }

    std::env::remove_var("KHIVE_DB");
    std::env::remove_var("KHIVE_PACKS");
    std::env::remove_var("KHIVE_REQUIRE_ATTRIBUTED_ACTOR");

    let seat_dir = tempfile::tempdir().expect("seat tempdir");
    let _seat_env = SeatEnv::enter(seat_dir.path());
    let config_dir = tempfile::tempdir().expect("config tempdir");
    let config_path = config_dir.path().join("broken.toml");
    std::fs::write(&config_path, "this is not [valid toml\n").expect("write malformed config");

    let error = run_pending_events_with_config(None, Some(&config_path), "local", false)
        .await
        .expect_err("an invalid explicit config must fail the build");

    assert!(
        error
            .downcast_ref::<crate::serve::DatabaseOverrideConflict>()
            .is_none(),
        "not a database-override conflict: {error:?}"
    );
    let rendered = format!("{error:#}");
    assert!(
        rendered.contains("pending-events: build server"),
        "non-conflict build failures keep the generic provenance: {rendered}"
    );
    assert!(
        rendered.contains("config error"),
        "the underlying config failure must remain in the chain: {rendered}"
    );
}

/// An explicit `--config` naming a MISSING file must fail loud, not run
/// the drain with defaults; the error surfaces wrapped in the generic
/// build context, not as a `DatabaseOverrideConflict`.
#[tokio::test]
#[serial_test::serial]
#[serial_test::serial(config_ledger)]
async fn run_pending_events_fails_loud_for_missing_explicit_config() {
    if crate::test_isolation::rerun_with_private_home() {
        return;
    }

    std::env::remove_var("KHIVE_DB");
    std::env::remove_var("KHIVE_PACKS");
    std::env::remove_var("KHIVE_REQUIRE_ATTRIBUTED_ACTOR");

    let seat_dir = tempfile::tempdir().expect("seat tempdir");
    let _seat_env = SeatEnv::enter(seat_dir.path());
    let config_dir = tempfile::tempdir().expect("config tempdir");
    let missing_config = config_dir.path().join("does-not-exist.toml");

    let error = run_pending_events_with_config(None, Some(&missing_config), "local", false)
        .await
        .expect_err("a missing explicit config must fail loud, not run with defaults");

    assert!(
        error
            .downcast_ref::<crate::serve::DatabaseOverrideConflict>()
            .is_none(),
        "not a database-override conflict: {error:?}"
    );
    let rendered = format!("{error:#}");
    assert!(
        rendered.contains("pending-events: build server"),
        "non-conflict build failures keep the generic provenance: {rendered}"
    );
    assert!(
        rendered.contains("does not exist"),
        "the underlying missing-file failure must name the selected path: {rendered}"
    );
    assert!(
        rendered.contains("does-not-exist.toml"),
        "the error must name the missing file the operator selected: {rendered}"
    );
}

/// The wrapper seam (`build_server_with_explicit_namespace`, called by
/// `run_pending_events` with `namespace_explicit: true, actor_explicit:
/// false`) must let a `"local"`-resolved default namespace fall through
/// to the project-configured actor — never clear it the way a genuine
/// `--actor`/`--namespace` CLI override would (`build_server`'s own,
/// correctly-narrower semantic). Regression for PR #782:
/// before this fix, `run_pending_events` called
/// `build_server` directly with a synthesized `namespace: Some("local")`,
/// which `resolve_cli_namespace` reported as `explicit = true` and
/// `build_server` then fed into BOTH `namespace_explicit` AND
/// `actor_explicit`, tripping the "genuinely explicit actor tier
/// requesting anonymous" branch in `resolve_runtime_config` and silently
/// discarding the configured `[actor] id`.
#[tokio::test]
#[serial_test::serial]
#[serial_test::serial(config_ledger)]
async fn wrapper_seam_falls_through_to_project_actor_instead_of_clearing_it() {
    if crate::test_isolation::rerun_with_private_home() {
        return;
    }

    std::env::remove_var("KHIVE_ACTOR");
    std::env::remove_var("KHIVE_DB");
    std::env::remove_var("KHIVE_PACKS");
    std::env::remove_var("KHIVE_REQUIRE_ATTRIBUTED_ACTOR");

    let seat_dir = tempfile::tempdir().expect("seat tempdir");
    write_project_actor_config(seat_dir.path(), "lambda:pending-events-tenant");
    let _seat_env = SeatEnv::enter(seat_dir.path());

    let args = crate::args::Args {
        db: Some(":memory:".to_string()),
        actor: None,
        namespace: None,
        no_embed: false,
        pack: Vec::new(),
        catalog_verbosity: crate::args::CatalogVerbosity::Full,
        config: None,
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
    let ns = Namespace::parse("local").expect("local namespace");

    // The seam `run_pending_events` actually calls: namespace is a real
    // default (`namespace_explicit: true`) but NOT an actor override
    // (`actor_explicit: false`).
    let (_server, schedule_rt) =
        crate::serve::build_server_with_explicit_namespace(&args, ns, true, false)
            .await
            .expect("build_server_with_explicit_namespace must succeed");
    let rt = schedule_rt.expect("\"schedule\" pack is in the default pack set");
    assert_eq!(
        rt.config().actor_id.as_deref(),
        Some("lambda:pending-events-tenant"),
        "a default namespace resolving to \"local\" must fall through to the \
             project-configured [actor] id, not clear it as if it were an explicit \
             --actor/--namespace override"
    );
}

/// Positive control for the failure mode the fix above closes: routing
/// the same inputs through `build_server` (the genuine CLI-flag seam,
/// unchanged by this fix) DOES clear the actor, because there a
/// present namespace value really does mean "the operator typed
/// --namespace". This documents why `run_pending_events` must not reuse
/// that entry point for a synthesized, non-CLI-parsed namespace default.
#[tokio::test]
#[serial_test::serial]
#[serial_test::serial(config_ledger)]
async fn build_server_cli_seam_clears_actor_for_explicit_local_namespace() {
    if crate::test_isolation::rerun_with_private_home() {
        return;
    }

    std::env::remove_var("KHIVE_ACTOR");
    std::env::remove_var("KHIVE_DB");
    std::env::remove_var("KHIVE_PACKS");
    std::env::remove_var("KHIVE_REQUIRE_ATTRIBUTED_ACTOR");

    let seat_dir = tempfile::tempdir().expect("seat tempdir");
    write_project_actor_config(seat_dir.path(), "lambda:pending-events-tenant");
    let _seat_env = SeatEnv::enter(seat_dir.path());

    let args = crate::args::Args {
        db: Some(":memory:".to_string()),
        actor: None,
        namespace: Some("local".to_string()),
        no_embed: false,
        pack: Vec::new(),
        catalog_verbosity: crate::args::CatalogVerbosity::Full,
        config: None,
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

    let (_server, schedule_rt) = crate::serve::build_server(&args)
        .await
        .expect("build_server must succeed");
    let rt = schedule_rt.expect("\"schedule\" pack is in the default pack set");
    assert_eq!(
        rt.config().actor_id,
        None,
        "build_server's genuine CLI-flag seam must still treat a present --namespace \
             value as an explicit actor override and clear the actor for \"local\" — this \
             is correct CLI behavior, unaffected by the wrapper-seam fix"
    );
}

/// `run_pending_events` (the actual `kkernel exec --pending-events`
/// entry point, not the lower-level `drain_for_test` helper) must
/// succeed under strict actor mode when a project `[actor] id` is
/// configured — proving the wrapper's server construction no longer
/// spuriously trips `enforce_strict_actor_mode` the way routing through
/// `build_server`'s actor-clearing path would have.
#[tokio::test]
#[serial_test::serial]
#[serial_test::serial(config_ledger)]
async fn wrapper_succeeds_under_strict_actor_mode_with_configured_project_actor() {
    if crate::test_isolation::rerun_with_private_home() {
        return;
    }

    std::env::remove_var("KHIVE_ACTOR");
    std::env::remove_var("KHIVE_DB");
    std::env::remove_var("KHIVE_PACKS");
    let prev_strict = std::env::var("KHIVE_REQUIRE_ATTRIBUTED_ACTOR").ok();
    std::env::set_var("KHIVE_REQUIRE_ATTRIBUTED_ACTOR", "1");

    let seat_dir = tempfile::tempdir().expect("seat tempdir");
    write_project_actor_config(seat_dir.path(), "lambda:pending-events-tenant");
    let _seat_env = SeatEnv::enter(seat_dir.path());

    let result = run_pending_events(Some(":memory:"), "local", false).await;

    match prev_strict {
        Some(v) => std::env::set_var("KHIVE_REQUIRE_ATTRIBUTED_ACTOR", v),
        None => std::env::remove_var("KHIVE_REQUIRE_ATTRIBUTED_ACTOR"),
    }

    result.expect(
        "run_pending_events must succeed under strict actor mode when a project \
             [actor] id is configured — the same config a live `kkernel mcp --daemon` \
             boot in this project would resolve",
    );
}

// ── scheduled-error-scan: falsifiability arms ───────────────────────────
//
// A handler failure whose message matches a real credential pattern must
// never reach a stored `scheduled_event` record, the emitted delivery-
// failure log, or the durable `schedule.remind.fire` audit event in raw
// form -- but on the drain's two direct-SQL receipt writes (this is the
// DRAIN path: the dispatch already happened and the lease is already
// held), the real outcome must still land durably, masked rather than
// refused, so the row leaves `"firing"` instead of sitting there for
// expired-lease recovery to reclassify it as `"indeterminate"`.
// `AKIAIOSFODNN7EXAMPLE` is AWS's own published example access-key // gitleaks:allow
// id (docs.aws.amazon.com), obviously synthetic and recognized by the
// `aws-access-key-id` detector regardless of surrounding prose.
