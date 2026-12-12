//! Real daemon process: cold ledger repair must not occupy its async worker.

use super::*;
use khive_db::test_hooks::TestHooks;
use khive_db::StorageBackend;
use khive_runtime::{KhiveRuntime, Namespace, RuntimeConfig};
use khive_storage::{Entity, EventFilter};
use rusqlite::hooks::{AuthAction, AuthContext, Authorization};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::unix::OwnedReadHalf;
use tokio::net::{UnixListener, UnixStream};
use uuid::Uuid;

const HELPER: &str = "daemon::notes_repair_responsiveness_tests::notes_repair_daemon_child";
const CONTROL: &str = "KHIVE_NOTES_REPAIR_CONTROL";
const DATABASE: &str = "KHIVE_NOTES_REPAIR_DATABASE";
const STARTUP: Duration = Duration::from_secs(10);
const RESPONSIVE: Duration = Duration::from_secs(2);

struct DaemonEnvironment;

impl Drop for DaemonEnvironment {
    fn drop(&mut self) {
        for name in [
            "KHIVE_SOCKET",
            "KHIVE_PID",
            "KHIVE_LOCK",
            "KHIVE_REQUEST_READ_TIMEOUT_SECS",
        ] {
            std::env::remove_var(name);
        }
    }
}

struct DaemonChild(Child);

impl Drop for DaemonChild {
    fn drop(&mut self) {
        if !matches!(self.0.try_wait(), Ok(Some(_))) {
            let _ = self.0.kill();
        }
        let _ = self.0.wait();
    }
}

async fn control_message(
    reader: &mut tokio::io::Lines<BufReader<OwnedReadHalf>>,
    deadline: Duration,
) -> Value {
    let line = tokio::time::timeout(deadline, reader.next_line())
        .await
        .expect("daemon control message deadline")
        .expect("read daemon control message")
        .expect("daemon closed control channel");
    serde_json::from_str(&line).expect("control JSON")
}

fn frame(config_id: &str, ops: String) -> DaemonRequestFrame {
    DaemonRequestFrame {
        ops,
        namespace: "test".into(),
        config_id: config_id.into(),
        protocol_version: PROTOCOL_VERSION,
        format: Some("json".into()),
        presentation: Some("verbose".into()),
        from_wire: false,
        ..Default::default()
    }
}

async fn entity_read(config_id: &str, id: &str) {
    let request = frame(config_id, format!(r#"get(id="{id}", namespace="test")"#));
    let response = tokio::time::timeout(RESPONSIVE, try_forward_inner(&request))
        .await
        .expect("entity read must answer outside the held-lock interval");
    let ForwardOutcome::Response(response) = response else {
        panic!("second connection did not return a response: {response:?}");
    };
    assert!(response.ok, "{response:?}");
    let body: Value = serde_json::from_str(response.result.as_deref().expect("get result"))
        .expect("get response JSON");
    assert_eq!(body["results"][0]["ok"], true, "{body}");
    assert_eq!(body["results"][0]["result"]["id"], id, "{body}");
    assert_eq!(
        body["results"][0]["result"]["name"], "independent read",
        "{body}"
    );
}

async fn identity_read(config_id: &str) {
    // Reduced audit mode already omits this trusted success row. An ordinary
    // get still owes an audit write, which legitimately waits on this same
    // volume lease; this RPC measures async-worker responsiveness instead.
    let request = frame(config_id, "whoami()".into());
    let response = tokio::time::timeout(RESPONSIVE, try_forward_inner(&request))
        .await
        .expect("independent identity read must answer while repair waits");
    let ForwardOutcome::Response(response) = response else {
        panic!("independent connection did not return a response: {response:?}");
    };
    assert!(response.ok, "{response:?}");
    let body: Value = serde_json::from_str(response.result.as_deref().unwrap()).unwrap();
    assert_eq!(body["results"][0]["ok"], true, "{body}");
    let identity = &body["results"][0]["result"];
    assert_eq!(identity["namespace"], "local", "{body}");
    assert_eq!(identity["visible_namespaces"], json!(["local"]), "{body}");
    assert_eq!(identity["actor_id"], "local", "{body}");
    assert_eq!(identity["unattributed"], true, "{body}");
}

#[tokio::test(flavor = "current_thread")]
#[serial_test::serial]
async fn separate_daemon_serves_reads_and_timers_during_cold_notes_repair() {
    if crate::test_isolation::rerun_with_private_home() {
        return;
    }
    super::test_harness::clear_daemon_env();
    reset_fallback_counters();
    let dir = tempfile::Builder::new()
        .prefix("kh-nseq-")
        .tempdir_in("/tmp")
        .unwrap();
    let socket = dir.path().join("s");
    let control = dir.path().join("c");
    let database = dir.path().join("db");
    let child_home = dir.path().join("home");
    std::fs::create_dir(&child_home).unwrap();
    let listener = UnixListener::bind(&control).unwrap();
    std::env::set_var("KHIVE_SOCKET", &socket);
    std::env::set_var("KHIVE_PID", dir.path().join("p"));
    std::env::set_var("KHIVE_LOCK", dir.path().join("l"));
    std::env::set_var("KHIVE_REQUEST_READ_TIMEOUT_SECS", "2");
    let environment = DaemonEnvironment;
    let mut child = DaemonChild(
        Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                HELPER,
                "--ignored",
                "--nocapture",
                "--test-threads=1",
            ])
            .env_clear()
            .envs(
                std::env::vars_os().filter(|(key, _)| !key.to_string_lossy().starts_with("KHIVE_")),
            )
            .env("HOME", &child_home)
            .env("USERPROFILE", &child_home)
            .env("XDG_CONFIG_HOME", child_home.join("config"))
            .env("XDG_CACHE_HOME", child_home.join("cache"))
            .env("KHIVE_TEST_HARNESS", "1")
            .env("KHIVE_VOLUME_LOCK_DIR", dir.path().join("volume-locks"))
            .env("KHIVE_SOCKET", &socket)
            .env("KHIVE_PID", dir.path().join("p"))
            .env("KHIVE_LOCK", dir.path().join("l"))
            .env("KHIVE_RECOVERER_LOCK", dir.path().join("r"))
            // A server-side deadline must not race the two-second client deadline.
            .env("KHIVE_REQUEST_READ_TIMEOUT_SECS", "10")
            .env("KHIVE_AUDIT_SUCCESS_ROWS", "reduced")
            .env(CONTROL, &control)
            .env(DATABASE, &database)
            .current_dir(dir.path())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("spawn separate real daemon"),
    );
    assert_ne!(child.0.id(), std::process::id());
    let (control, _) = tokio::time::timeout(STARTUP, listener.accept())
        .await
        .unwrap()
        .unwrap();
    let (reader, mut writer) = control.into_split();
    let mut reader = BufReader::new(reader).lines();
    let ready = control_message(&mut reader, STARTUP).await;
    assert_eq!(ready["phase"], "ready", "{ready}");
    assert_eq!(ready["pid"], child.0.id());
    assert_eq!(ready["repair_runs"], 0);
    eprintln!("NOTES_REPAIR_CHILD_READY pid={}", child.0.id());
    let config_id = ready["config_id"].as_str().unwrap();
    let entity = ready["entity"].as_str().unwrap();
    entity_read(config_id, entity).await;

    // This deliberately uncooperative connection reproduces the issue's SQLite
    // busy wait; it does not acquire the earlier cooperative volume lease.
    let blocker = rusqlite::Connection::open(&database).unwrap();
    blocker.execute_batch("BEGIN IMMEDIATE").unwrap();
    let create = frame(
        config_id,
        "create(kind=\"observation\", content=\"held repair\", skip_dedup_check=true)".into(),
    );
    let started = Instant::now();
    let pending = tokio::spawn(async move {
        let never_spawn =
            || -> std::io::Result<Child> { panic!("existing child must never be replaced") };
        forward_or_spawn_with(&create, &never_spawn).await
    });
    let entered = control_message(&mut reader, RESPONSIVE).await;
    assert_eq!(entered["phase"], "repair_entered", "{entered}");
    assert!(!blocker.is_autocommit());
    assert!(!pending.is_finished());
    eprintln!("NOTES_REPAIR_ENTERED_WHILE_LOCK_HELD");
    identity_read(config_id).await;
    eprintln!("NOTES_REPAIR_INDEPENDENT_RPC_COMPLETED");
    let timer = control_message(&mut reader, RESPONSIVE).await;
    assert_eq!(timer["phase"], "timer_after_repair", "{timer}");
    assert!(timer["elapsed_ms"].as_u64().unwrap() < 1_000, "{timer}");
    assert!(
        !blocker.is_autocommit(),
        "child timer must fire before release"
    );
    eprintln!(
        "NOTES_REPAIR_CHILD_TIMER_COMPLETED elapsed_ms={}",
        timer["elapsed_ms"]
    );

    let out = tokio::time::timeout(Duration::from_secs(3), pending)
        .await
        .unwrap()
        .unwrap();
    let Some(Err(error)) = out else {
        panic!("held write must outlast client deadline: {out:?}");
    };
    let data = error.data.expect("daemon_slow evidence");
    assert_eq!(data["reason"], "daemon_slow", "{data}");
    assert_eq!(data["phase"], "after_write", "{data}");
    assert_eq!(data["domain_disposition"], "unknown", "{data}");
    assert!(
        (1_500..=3_000).contains(&data["elapsed_ms"].as_u64().unwrap()),
        "{data}"
    );
    assert!(started.elapsed() < Duration::from_secs(4));
    eprintln!(
        "NOTES_REPAIR_CLIENT_DEADLINE elapsed_ms={}",
        data["elapsed_ms"]
    );
    blocker.execute_batch("ROLLBACK").unwrap();
    writer.write_all(b"released\n").await.unwrap();
    let before_read = control_message(&mut reader, STARTUP).await;
    assert_eq!(
        before_read["phase"], "repair_before_notes_read",
        "{before_read}"
    );
    assert_eq!(
        before_read["repair_runs"], 1,
        "the held-lock create must repair before the helper's notes_async: {before_read}"
    );
    eprintln!("NOTES_REPAIR_CREATE_PROVED runs=1");
    let completed = control_message(&mut reader, STARTUP).await;
    assert_eq!(completed["phase"], "repaired", "{completed}");
    assert_eq!(completed["repair_runs"], 1);
    assert!(completed["legacy_sequence"].as_i64().unwrap() > 0);
    entity_read(config_id, entity).await;
    eprintln!("NOTES_REPAIR_RECOVERED runs=1");
    writer.write_all(b"stop\n").await.unwrap();
    let deadline = tokio::time::Instant::now() + STARTUP;
    loop {
        if let Some(status) = child.0.try_wait().unwrap() {
            assert!(status.success(), "daemon helper failed: {status}");
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "daemon helper did not exit"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    drop(environment);
    super::test_harness::clear_daemon_env();
    reset_fallback_counters();
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "exact subprocess helper for separate_daemon_serves_reads_and_timers_during_cold_notes_repair"]
async fn notes_repair_daemon_child() {
    let database = PathBuf::from(std::env::var_os(DATABASE).expect("child database"));
    let backend = Arc::new(
        StorageBackend::sqlite_for_test_with_journal_mode_in(
            &database,
            true,
            Duration::from_secs(10),
            database.with_extension("volume-locks"),
        )
        .unwrap(),
    );
    backend.prepare_core_schema().unwrap();
    backend.prepare_serving_store_schemas().unwrap();
    let runtime = KhiveRuntime::from_backend(
        backend.clone(),
        RuntimeConfig {
            db_path: Some(database),
            default_namespace: Namespace::parse("test").unwrap(),
            embedding_model: None,
            additional_embedding_models: vec![],
            packs: vec!["kg".into()],
            ..RuntimeConfig::default()
        },
    );
    let token = runtime
        .authorize(Namespace::parse("test").unwrap())
        .unwrap();
    let entity = Entity::new("test", "concept", "independent read");
    runtime
        .entities(&token)
        .unwrap()
        .upsert_entity(entity.clone())
        .await
        .unwrap();
    let legacy = Uuid::new_v4();
    backend
        .pool()
        .try_writer()
        .unwrap()
        .autocommit_sqlite(|conn| {
            conn.execute(
                concat!(
                    "INSERT INTO notes(id,namespace,kind,content,created_at,updated_at) ",
                    "VALUES (?1,'test','observation','legacy',1,1)"
                ),
                [legacy.to_string()],
            )?;
            conn.execute(
                "DELETE FROM notes_seq WHERE note_id=?1",
                [legacy.to_string()],
            )?;
            Ok(())
        })
        .unwrap();
    let server = crate::server::KhiveMcpServer::new(runtime.clone()).unwrap();
    assert_eq!(
        backend.notes_seq_repair_run_count(),
        0,
        "fixture must keep the ledger cold"
    );
    let config_id = server.config_id().to_owned();
    let control = UnixStream::connect(PathBuf::from(std::env::var_os(CONTROL).unwrap()))
        .await
        .unwrap();
    let (reader, mut writer) = control.into_split();
    let mut reader = BufReader::new(reader).lines();
    let (messages, mut queue) = tokio::sync::mpsc::unbounded_channel::<Value>();
    let control_writer = tokio::spawn(async move {
        while let Some(message) = queue.recv().await {
            let mut bytes = serde_json::to_vec(&message).unwrap();
            bytes.push(b'\n');
            writer.write_all(&bytes).await.unwrap();
        }
    });
    let (entered, mut entry_times) = tokio::sync::mpsc::unbounded_channel::<Instant>();
    let once = Arc::new(AtomicBool::new(false));
    {
        let messages = messages.clone();
        let entered = entered.clone();
        backend
            .pool()
            .try_writer()
            .unwrap()
            .autocommit_sqlite(|conn| {
                conn.test_authorizer(Some(move |context: AuthContext<'_>| {
                    if matches!(
                        context.action,
                        AuthAction::Insert {
                            table_name: "notes_seq"
                        }
                    ) && !once.swap(true, Ordering::AcqRel)
                    {
                        let started = Instant::now();
                        messages.send(json!({"phase":"repair_entered"})).unwrap();
                        entered.send(started).unwrap();
                    }
                    Authorization::Allow
                }))
            })
            .unwrap();
    }
    let timer_messages = messages.clone();
    let timer = tokio::spawn(async move {
        let started = entry_times
            .recv()
            .await
            .expect("authorizer entry timestamp");
        tokio::time::sleep(Duration::from_millis(20)).await;
        timer_messages.send(json!({"phase":"timer_after_repair", "elapsed_ms":started.elapsed().as_millis() as u64})).unwrap();
    });
    let daemon = tokio::spawn(async move { khive_runtime::daemon::run_daemon(server).await });
    drop(super::test_harness::connect_when_ready(&socket_path()).await);
    // KG warmup records lifecycle events on this volume. Wait for its actual
    // terminal event before admitting the external lock, so warmup cannot own
    // the writer ahead of the cold notes request. No elapsed sleep is readiness.
    let local = runtime.authorize(Namespace::local()).unwrap();
    let events = runtime.events(&local).unwrap();
    tokio::time::timeout(STARTUP, async {
        loop {
            let completed = events
                .count_events(EventFilter {
                    verbs: vec!["kg.embedder_warm".into()],
                    kinds: vec![khive_types::EventKind::PhaseCompleted],
                    ..Default::default()
                })
                .await
                .unwrap();
            if completed == 1 {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("real KG warmup must finish before the held-lock interval");
    messages.send(json!({"phase":"ready", "pid":std::process::id(), "config_id":config_id, "entity":entity.id, "repair_runs":backend.notes_seq_repair_run_count()})).unwrap();
    let released = tokio::time::timeout(STARTUP, reader.next_line())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(released.as_deref(), Some("released"));
    // Lock release can precede the admitted worker's completion. Observe only
    // its counter here; calling notes_async would repair the test's own evidence.
    let _ = tokio::time::timeout(RESPONSIVE, async {
        while backend.notes_seq_repair_run_count() == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    messages.send(json!({"phase":"repair_before_notes_read", "repair_runs":backend.notes_seq_repair_run_count()})).unwrap();
    let notes = tokio::time::timeout(STARTUP, runtime.notes_async(&token))
        .await
        .unwrap()
        .unwrap();
    messages.send(json!({"phase":"repaired", "repair_runs":backend.notes_seq_repair_run_count(), "legacy_sequence":notes.note_sequence(legacy).await.unwrap()})).unwrap();
    let stop = tokio::time::timeout(STARTUP, reader.next_line())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stop.as_deref(), Some("stop"));
    timer.await.unwrap();
    daemon.abort();
    let _ = daemon.await;
    control_writer.abort();
    let _ = control_writer.await;
}
