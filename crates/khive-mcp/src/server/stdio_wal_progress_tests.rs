//! Passive checkpoint progress around a live file-backed stdio session.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use khive_db::{CheckpointResult, ConnectionPool, StorageBackend};
use khive_runtime::{KhiveRuntime, Namespace, RuntimeConfig};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};

use super::KhiveMcpServer;

const CHILD_DATABASE: &str = "KHIVE_MCP_STDIO_WAL_TEST_DATABASE";
// Bound a stalled test process.
const WAIT: Duration = Duration::from_secs(30);

struct Session {
    child: Child,
    input: ChildStdin,
    output: BufReader<ChildStdout>,
    stderr: PathBuf,
}

impl Session {
    fn start(database: &Path) -> Self {
        let stderr = database.with_extension("stderr");
        let test = std::thread::current()
            .name()
            .expect("named libtest thread")
            .to_owned();
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                &test,
                "--nocapture",
                "--test-threads=1",
                "--quiet",
            ])
            .env(CHILD_DATABASE, database)
            .env("KHIVE_NO_DAEMON", "1")
            .env("KHIVE_BRIDGE_IDLE_TIMEOUT_SECS", "0")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(std::fs::File::create(&stderr).unwrap())
            .kill_on_drop(true)
            .spawn()
            .expect("spawn only this fixture's stdio server");
        let input = child.stdin.take().unwrap();
        let output = BufReader::new(child.stdout.take().unwrap());
        Self {
            child,
            input,
            output,
            stderr,
        }
    }

    async fn send(&mut self, value: Value) {
        let mut bytes = serde_json::to_vec(&value).unwrap();
        bytes.push(b'\n');
        tokio::time::timeout(WAIT, self.input.write_all(&bytes))
            .await
            .expect("stdio write made progress")
            .unwrap();
        self.input.flush().await.unwrap();
    }

    async fn reply(&mut self, id: u64) -> Value {
        tokio::time::timeout(WAIT, async {
            loop {
                let mut line = String::new();
                assert_ne!(
                    self.output.read_line(&mut line).await.unwrap(),
                    0,
                    "server closed before replying: {}",
                    std::fs::read_to_string(&self.stderr).unwrap()
                );
                // --quiet leaves only libtest's pre-test banner before the
                // real stdio JSON-RPC stream. No product response is skipped.
                if line.trim().is_empty() || line.trim() == "running 1 test" {
                    continue;
                }
                let reply: Value = serde_json::from_str(&line).expect("JSON-RPC response");
                assert_eq!(reply["id"], id, "{reply}");
                assert!(reply.get("error").is_none(), "{reply}");
                return reply;
            }
        })
        .await
        .expect("stdio response made progress")
    }

    async fn initialize(&mut self) {
        self.send(json!({
            "jsonrpc":"2.0", "id":1, "method":"initialize",
            "params":{
                "protocolVersion":"2025-11-25", "capabilities":{},
                "clientInfo":{"name":"checkpoint-fixture", "version":"1"}
            }
        }))
        .await;
        assert_eq!(
            self.reply(1).await["result"]["protocolVersion"],
            "2025-11-25"
        );
        self.send(json!({"jsonrpc":"2.0", "method":"notifications/initialized"}))
            .await;
    }

    async fn call(&mut self, id: u64, verb: &str, args: Value) -> Value {
        self.send(json!({
            "jsonrpc":"2.0", "id":id, "method":"tools/call",
            "params":{"name":"request", "arguments":{
                "ops":serde_json::to_string(&json!([{"tool":verb,"args":args}])).unwrap(),
                "format":"json", "presentation":"verbose"
            }}
        }))
        .await;
        let wire = self.reply(id).await;
        assert_eq!(wire["result"]["isError"], false, "{wire}");
        let envelope: Value = serde_json::from_str(
            wire["result"]["content"][0]["text"]
                .as_str()
                .expect("request envelope text"),
        )
        .unwrap();
        assert_eq!(envelope["summary"]["succeeded"], 1, "{envelope}");
        assert_eq!(envelope["summary"]["failed"], 0, "{envelope}");
        assert_eq!(envelope["results"][0]["ok"], true, "{envelope}");
        envelope["results"][0]["result"].clone()
    }

    fn assert_alive(&mut self) {
        assert!(self.child.try_wait().unwrap().is_none());
    }

    async fn eof(self) {
        let Self {
            mut child,
            input,
            mut output,
            stderr,
        } = self;
        // Closing only the input pipe must end the actual serve_stdio call.
        // No cancellation token or kill is used for the successful shutdown.
        drop(input);
        let status = tokio::time::timeout(WAIT, child.wait())
            .await
            .expect("stdio server exited after EOF")
            .unwrap();
        assert!(
            status.success(),
            "stdio fixture failed: {}",
            std::fs::read_to_string(stderr).unwrap()
        );
        let mut tail = String::new();
        output.read_to_string(&mut tail).await.unwrap();
        assert!(tail.contains("1 passed; 0 failed"), "{tail}");
    }
}

fn passive(pool: &ConnectionPool) -> CheckpointResult {
    let result = pool.try_checkpoint_nowait().unwrap().passive().unwrap();
    assert_eq!(result.busy, 0, "{result:?}");
    assert!(
        result.log_frames > 0,
        "a nonempty WAL is required: {result:?}"
    );
    result
}

fn committed_description(writer: &rusqlite::Connection, id: &str, value: &str) {
    assert_eq!(
        writer
            .execute(
                "UPDATE entities SET description=?1, version=version+1, updated_at=updated_at+1 \
                 WHERE id=?2 AND namespace='local'",
                rusqlite::params![value, id],
            )
            .unwrap(),
        1
    );
    assert!(writer.is_autocommit(), "the independent write committed");
}

fn description(reader: &rusqlite::Connection, id: &str) -> String {
    reader
        .query_row(
            "SELECT description FROM entities WHERE id=?1",
            [id],
            |row| row.get(0),
        )
        .unwrap()
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn idle_stdio_reads_allow_passive_checkpoint_progress() {
    if crate::test_isolation::rerun_with_private_home() {
        return;
    }
    let home = PathBuf::from(std::env::var_os("HOME").unwrap())
        .canonicalize()
        .unwrap();
    if let Some(database) = std::env::var_os(CHILD_DATABASE) {
        let database = PathBuf::from(database);
        assert!(database.is_absolute() && database.starts_with(&home));
        assert_eq!(std::env::var("KHIVE_NO_DAEMON").unwrap(), "1");
        let runtime = KhiveRuntime::new(RuntimeConfig {
            db_path: Some(database.clone()),
            events_split: None,
            default_namespace: Namespace::local(),
            actor_id: Some("stdio-checkpoint-fixture".into()),
            packs: vec!["kg".into()],
            volume_lock_dir: Some(home.join("volume-locks")),
            ..RuntimeConfig::no_embeddings()
        })
        .unwrap();
        assert_eq!(
            runtime.backend().pool().canonical_path(),
            Some(database.as_path())
        );
        KhiveMcpServer::new(runtime)
            .unwrap()
            .serve_stdio()
            .await
            .unwrap();
        return;
    }

    let directory = tempfile::tempdir_in(&home).unwrap();
    let database = directory.path().join("stdio.db");
    let mut session = Session::start(&database);
    session.initialize().await;
    let created = session
        .call(
            2,
            "create",
            json!({
                "kind":"concept", "name":"Checkpoint fixture", "description":"initial",
                "skip_dedup_check":true
            }),
        )
        .await;
    let id = created["id"].as_str().expect("created entity ID");
    uuid::Uuid::parse_str(id).unwrap();
    let first = session.call(3, "get", json!({"id":id})).await;
    assert_eq!(first["description"], "initial");

    // This separate pool exposes the ordinary typed PASSIVE capability. It
    // neither borrows a server reader nor starts a checkpoint background loop.
    let backend = StorageBackend::sqlite_for_test_with_journal_mode_in(
        &database,
        true,
        Duration::from_secs(1),
        home.join("volume-locks"),
    )
    .unwrap();
    assert_eq!(backend.pool().canonical_path(), Some(database.as_path()));
    let writer = rusqlite::Connection::open(&database).unwrap();
    writer.pragma_update(None, "wal_autocheckpoint", 0).unwrap();
    let mode: String = writer
        .query_row("PRAGMA journal_mode", [], |row| row.get(0))
        .unwrap();
    assert_eq!(mode, "wal");

    // The successful get reply is the idle boundary: no sleep or age threshold
    // is needed, and the server and both stdio pipes stay alive through the probe.
    committed_description(&writer, id, "first commit");
    session.assert_alive();
    let clear = passive(backend.pool());
    assert_eq!(clear.checkpointed_frames, clear.log_frames, "{clear:?}");
    let second = session.call(4, "get", json!({"id":id})).await;
    assert_eq!(second["description"], "first commit");

    // Positive control: a real, independently held read snapshot must prevent
    // full backfill. It is not attributed to the stdio bridge.
    let pin = rusqlite::Connection::open(&database).unwrap();
    pin.execute_batch("BEGIN DEFERRED").unwrap();
    assert_eq!(description(&pin, id), "first commit");
    committed_description(&writer, id, "second commit");
    let held = passive(backend.pool());
    assert!(held.checkpointed_frames < held.log_frames, "{held:?}");
    assert_eq!(description(&pin, id), "first commit");
    let third = session.call(5, "get", json!({"id":id})).await;
    assert_eq!(third["description"], "second commit");
    pin.execute_batch("ROLLBACK").unwrap();
    assert_eq!(description(&pin, id), "second commit");
    let released = passive(backend.pool());
    assert_eq!(
        released.checkpointed_frames, released.log_frames,
        "{released:?}"
    );

    // A second independent burst rules out an unused reader or empty-WAL pass.
    committed_description(&writer, id, "third commit");
    session.assert_alive();
    let again = passive(backend.pool());
    assert_eq!(again.checkpointed_frames, again.log_frames, "{again:?}");
    let last = session.call(6, "get", json!({"id":id})).await;
    assert_eq!(last["description"], "third commit");
    session.eof().await;
}
