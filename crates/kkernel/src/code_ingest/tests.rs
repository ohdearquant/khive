#[test]
fn dry_run_snapshot_validates_captured_wal_environment() {
    if crate::test_process::run_in_child() {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let db = root.path().join("source.db");
    let seed = StorageBackend::sqlite_for_test(&db).unwrap();
    seed.prepare_core_schema().unwrap();
    drop(seed);
    let before = std::fs::read(&db).unwrap();
    std::env::set_var("KHIVE_SQLITE_WAL_CEILING_BYTES", "abc");
    let error = open_read_only_snapshot(&db)
        .err()
        .expect("SNAPSHOT_INVALID_ENV");
    assert!(
        matches!(error.downcast_ref::<khive_runtime::RuntimeError>(), Some(khive_runtime::RuntimeError::Storage(khive_storage::StorageError::Driver { source, .. })) if matches!(source.downcast_ref(), Some(khive_db::SqliteError::InvalidConfig(message)) if message.contains("KHIVE_SQLITE_WAL_CEILING_BYTES")))
    );
    for raw in ["0", "8192"] {
        std::env::set_var("KHIVE_SQLITE_WAL_CEILING_BYTES", raw);
        let (snapshot, _scratch) =
            open_read_only_snapshot(&db).expect("read-only ceiling is diagnostic");
        assert!(snapshot.is_read_only());
        assert_eq!(
            snapshot.pool_arc().config().wal_ceiling.bytes,
            raw.parse::<u64>().unwrap()
        );
        assert_eq!(
            snapshot.pool_arc().config().wal_ceiling.source,
            khive_runtime::WalCeilingSource::Environment
        );
    }
    assert_eq!(std::fs::read(&db).unwrap(), before);
}
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use khive_runtime::{
    EmbedderProvider, Gate, GateDecision, GateError, GateRef, GateRequest, RuntimeConfig,
    RuntimeError,
};
use lattice_embed::{EmbedError, EmbeddingModel, EmbeddingService, MAX_TEXT_BYTES};
use serial_test::serial;

use super::*;
use khive_storage::{SqlStatement, SqlValue};

struct WriteQueueEnvGuard {
    previous: Option<std::ffi::OsString>,
}

impl WriteQueueEnvGuard {
    fn unset() -> Self {
        let previous = std::env::var_os("KHIVE_WRITE_QUEUE");
        std::env::remove_var("KHIVE_WRITE_QUEUE");
        Self { previous }
    }
}

impl Drop for WriteQueueEnvGuard {
    fn drop(&mut self) {
        match &self.previous {
            Some(value) => std::env::set_var("KHIVE_WRITE_QUEUE", value),
            None => std::env::remove_var("KHIVE_WRITE_QUEUE"),
        }
    }
}

/// Pin `KHIVE_PACKS` to an explicit pack list for the guard's lifetime,
/// restoring the previous value on drop. Config resolution gives the
/// environment variable precedence over a config file's `[runtime].packs`
/// (`resolve_runtime_config_with_db_anchor` in `khive-mcp/src/serve.rs`),
/// so a test that names its pack set in a TOML fixture is still steered by
/// whatever the ambient shell exported unless the variable is pinned too.
/// Tests using this guard run in an exact child: restoring an environment
/// value does not stop unrelated concurrent readers from observing it.
struct PacksEnvGuard {
    previous: Option<std::ffi::OsString>,
}

impl PacksEnvGuard {
    fn pin(packs: &[&str]) -> Self {
        let previous = std::env::var_os("KHIVE_PACKS");
        std::env::set_var("KHIVE_PACKS", packs.join(","));
        Self { previous }
    }
}

impl Drop for PacksEnvGuard {
    fn drop(&mut self) {
        match &self.previous {
            Some(value) => std::env::set_var("KHIVE_PACKS", value),
            None => std::env::remove_var("KHIVE_PACKS"),
        }
    }
}

#[derive(Clone, Default)]
struct Capture(Arc<std::sync::Mutex<Vec<u8>>>);

impl std::io::Write for Capture {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

struct MakeCapture(Capture);

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for MakeCapture {
    type Writer = Capture;

    fn make_writer(&'a self) -> Self::Writer {
        self.0.clone()
    }
}

struct FixedEmbeddingService {
    dimensions: usize,
}

#[async_trait]
impl EmbeddingService for FixedEmbeddingService {
    async fn embed(
        &self,
        texts: &[String],
        _model: EmbeddingModel,
    ) -> std::result::Result<Vec<Vec<f32>>, EmbedError> {
        Ok(texts
            .iter()
            .map(|_| vec![1.0_f32; self.dimensions])
            .collect())
    }

    fn supports_model(&self, _model: EmbeddingModel) -> bool {
        true
    }

    fn name(&self) -> &'static str {
        "code-ingest-test"
    }
}

struct FixedEmbeddingProvider {
    name: String,
    dimensions: usize,
}

#[async_trait]
impl EmbedderProvider for FixedEmbeddingProvider {
    fn name(&self) -> &str {
        &self.name
    }

    fn dimensions(&self) -> usize {
        self.dimensions
    }

    async fn build(&self) -> std::result::Result<Arc<dyn EmbeddingService>, RuntimeError> {
        Ok(Arc::new(FixedEmbeddingService {
            dimensions: self.dimensions,
        }))
    }
}

fn base_args(findings: PathBuf, db: PathBuf) -> CodeIngestArgs {
    CodeIngestArgs {
        findings,
        source_run: Some("test-run".to_string()),
        db: Some(db.display().to_string()),
        namespace: "local".to_string(),
        dry_run: false,
        human: false,
    }
}

fn write_empty_test_config(dir: &Path) -> PathBuf {
    let path = dir.join("empty-khive-config.toml");
    std::fs::write(&path, "").expect("write isolated empty config");
    path
}

/// Like [`write_empty_test_config`] but names the pack set explicitly.
/// This only decides the pack set when `KHIVE_PACKS` is unset: the
/// environment variable outranks the file, so gate-path tests pair this
/// fixture with [`PacksEnvGuard::pin`] on the same list.
fn write_test_config_with_packs(dir: &Path, packs: &[&str]) -> PathBuf {
    let path = dir.join("packs-khive-config.toml");
    let list = packs
        .iter()
        .map(|p| format!("\"{p}\""))
        .collect::<Vec<_>>()
        .join(", ");
    std::fs::write(&path, format!("[runtime]\npacks = [{list}]\n"))
        .expect("write isolated pack-scoped config");
    path
}

async fn code_ingest_batch(args: CodeIngestArgs) -> Result<CodeIngestReport> {
    code_ingest_batch_with_runtime_setup(args, |_| Ok(())).await
}

fn install_test_embedders(runtime: &KhiveRuntime) -> Result<()> {
    for name in runtime.registered_embedding_model_names() {
        let dimensions = runtime.resolve_embedding_model(Some(&name))?.dimensions();
        runtime.try_register_embedder(FixedEmbeddingProvider { name, dimensions })?;
    }
    Ok(())
}

#[tokio::test]
async fn default_ingest_fixture_writes_without_model_cache() {
    if crate::test_process::run_in_child() {
        return;
    }
    let dir = tempfile::tempdir().expect("ingest fixture");
    let findings = write_valid_findings(dir.path());
    let report = code_ingest_batch(base_args(findings, dir.path().join("ingest.db")))
        .await
        .expect("offline fixture ingest");
    assert_eq!(report.entities_created, 1);
    assert_eq!(report.notes_created, 1);
    assert_eq!(report.edges_created, 1);
    let home = std::env::var_os("HOME").expect("private child HOME");
    assert!(
        std::fs::read_dir(home).unwrap().next().is_none(),
        "default ingest fixture must not create a native model cache"
    );
}

async fn code_ingest_batch_with_runtime_setup<F>(
    args: CodeIngestArgs,
    runtime_setup: F,
) -> Result<CodeIngestReport>
where
    F: FnOnce(&KhiveRuntime) -> Result<()>,
{
    let config = write_empty_test_config(
        args.findings
            .parent()
            .expect("findings fixture must have a parent directory"),
    );
    super::code_ingest_batch_with_provider_setup(
        args,
        Some(&config),
        None,
        install_test_embedders,
        runtime_setup,
    )
    .await
}

fn write_valid_findings(dir: &std::path::Path) -> PathBuf {
    let path = dir.join("findings.json");
    std::fs::write(
        &path,
        r#"{
                "audit": {
                    "date": "2026-07-11",
                    "scope": "khive-pack-code",
                    "repo": "ohdearquant/khive",
                    "branch": "feat/adr085-code-ingest-admin",
                    "commit": "abc1234",
                    "standards_file": "docs/standards.md"
                },
                "findings": [
                    {
                        "id": "F-001",
                        "title": "Example finding for a CLI integration test",
                        "severity": "medium",
                        "confidence": "high",
                        "failure_scenario": "Reproduced by running kkernel code-ingest twice.",
                        "evidence": "code_ingest.rs test",
                        "impact": "none, this is a test fixture"
                    }
                ]
            }"#,
    )
    .expect("write findings.json fixture");
    path
}

/// The selected default pack set. Gate-path tests write it into their
/// config fixture and pin `KHIVE_PACKS` to it ([`PacksEnvGuard::pin`]),
/// because the environment variable outranks the fixture and an ambient
/// value naming an unlinked pack would fail registry construction before
/// the gate is ever consulted.
fn selected_pack_names() -> Vec<String> {
    khive_runtime::RuntimeConfig::built_in_packs()
}

/// The gate fixtures cover every linked default pack and the ingest owner.
#[test]
fn selected_packs_match_linked_defaults() {
    let mut fixture = selected_pack_names();
    let mut declared: Vec<String> = PackRegistry::discovered_names()
        .into_iter()
        .filter(|name| *name != "telemetry")
        .map(str::to_owned)
        .collect();
    fixture.sort();
    declared.sort();
    assert!(fixture.iter().any(|name| name == "code"));
    assert_eq!(fixture, declared);
}

#[derive(Debug, Default)]
struct DenyFindingsIngestGate {
    requests: Mutex<Vec<GateRequest>>,
}

impl Gate for DenyFindingsIngestGate {
    fn check(&self, request: &GateRequest) -> std::result::Result<GateDecision, GateError> {
        self.requests
            .lock()
            .expect("gate requests lock")
            .push(request.clone());
        if request.verb == CODE_FINDINGS_INGEST_GATE_VERB {
            Ok(GateDecision::deny("findings ingest denied by test policy"))
        } else {
            Ok(GateDecision::allow())
        }
    }

    fn impl_name(&self) -> &'static str {
        "DenyFindingsIngestGate"
    }
}

#[derive(Debug, Default)]
struct AllowFindingsIngestGate;

impl Gate for AllowFindingsIngestGate {
    fn check(&self, _request: &GateRequest) -> std::result::Result<GateDecision, GateError> {
        Ok(GateDecision::allow())
    }

    fn impl_name(&self) -> &'static str {
        "AllowFindingsIngestGate"
    }
}

#[derive(Debug, Default)]
struct ErroringFindingsIngestGate;

impl Gate for ErroringFindingsIngestGate {
    fn check(&self, request: &GateRequest) -> std::result::Result<GateDecision, GateError> {
        if request.verb == CODE_FINDINGS_INGEST_GATE_VERB {
            Err(GateError::Internal(
                "test gate backend unreachable".to_string(),
            ))
        } else {
            Ok(GateDecision::allow())
        }
    }

    fn impl_name(&self) -> &'static str {
        "ErroringFindingsIngestGate"
    }
}

/// The single `code.findings_ingest` audit event persisted for this
/// batch, read back through a freshly opened runtime onto `db` (the
/// production function drops its own runtime, and with it its
/// `EventStore` handle, before returning).
///
/// Resolves through [`resolve_runtime_config`] exactly like the ingest
/// path itself rather than opening `db` directly: ADR-170 routes event
/// persistence to a sidecar database beside the main store, so a raw
/// `StorageBackend::sqlite_for_test(db).events()` read (the main store's own,
/// pre-ADR-170 event table) silently finds nothing.
async fn only_findings_ingest_event(db: &Path, config: &Path) -> khive_storage::Event {
    let cfg = resolve_runtime_config(RuntimeConfigInputs {
        db: Some(db.to_str().expect("utf8 path")),
        config: Some(config),
        namespace: Namespace::parse("local").expect("valid namespace"),
        namespace_explicit: true,
        actor_explicit: false,
        no_embed: true,
        packs: None,
        brain_profile: None,
    })
    .expect("resolve runtime config for event read-back");
    let runtime = KhiveRuntime::new(cfg).expect("open runtime for event read-back");
    let token = runtime
        .authorize(Namespace::parse("local").expect("valid namespace"))
        .expect("authorize local namespace for event read-back");
    let events = runtime.events(&token).expect("events store handle");
    let page = events
        .query_events(
            khive_storage::EventFilter {
                verbs: vec![CODE_FINDINGS_INGEST_GATE_VERB.to_string()],
                ..Default::default()
            },
            khive_storage::PageRequest::default(),
        )
        .await
        .expect("query code.findings_ingest audit events");
    assert_eq!(
        page.items.len(),
        1,
        "expected exactly one code.findings_ingest audit event, got {:?}",
        page.items
    );
    page.items.into_iter().next().expect("checked len == 1")
}

/// The gate fixtures name their pack set in TOML, but `KHIVE_PACKS`
/// outranks the file: with an ambient value naming an unlinked pack, the
/// registry would fail construction before the gate is consulted. The
/// guard pins the variable for the fixture's lifetime and restores the
/// ambient value afterwards.
#[serial]
#[test]
fn packs_env_guard_pins_the_fixture_pack_set_over_an_ambient_override() {
    if crate::test_process::run_in_child() {
        return;
    }

    let tmp = tempfile::TempDir::new().expect("temp dir");
    let selected = selected_pack_names();
    let packs: Vec<&str> = selected.iter().map(String::as_str).collect();
    let config = write_test_config_with_packs(tmp.path(), &packs);
    let db = tmp.path().join("hermetic.db");
    let resolve = || {
        resolve_runtime_config(RuntimeConfigInputs {
            db: Some(db.to_str().expect("utf8 path")),
            config: Some(&config),
            namespace: Namespace::parse("local").expect("valid namespace"),
            namespace_explicit: true,
            actor_explicit: false,
            no_embed: true,
            packs: None,
            brain_profile: None,
        })
        .expect("resolve runtime config")
        .packs
    };
    let expected = selected.clone();

    let previous = std::env::var_os("KHIVE_PACKS");
    std::env::set_var("KHIVE_PACKS", "kg,formal");
    // Control: the ambient value steers resolution past the fixture.
    assert_eq!(resolve(), vec!["kg".to_string(), "formal".to_string()]);
    {
        let _packs = PacksEnvGuard::pin(&packs);
        assert_eq!(
            resolve(),
            expected,
            "the pinned list must win over the ambient value"
        );
    }
    assert_eq!(
        std::env::var("KHIVE_PACKS").as_deref(),
        Ok("kg,formal"),
        "the guard must restore the ambient value it replaced"
    );
    match previous {
        Some(value) => std::env::set_var("KHIVE_PACKS", value),
        None => std::env::remove_var("KHIVE_PACKS"),
    }
}

#[serial]
#[tokio::test]
async fn code_ingest_batch_gate_denial_precedes_setup_and_record_writes() {
    if crate::test_process::run_in_child() {
        return;
    }

    let tmp = tempfile::TempDir::new().expect("temp dir");
    let selected = selected_pack_names();
    let packs: Vec<&str> = selected.iter().map(String::as_str).collect();
    let _packs = PacksEnvGuard::pin(&packs);
    let findings = write_valid_findings(tmp.path());
    let db = tmp.path().join("gate-denied.db");
    let config = write_test_config_with_packs(tmp.path(), &packs);
    let gate = Arc::new(DenyFindingsIngestGate::default());
    let setup_called = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let setup_called_in_closure = Arc::clone(&setup_called);

    let err = super::code_ingest_batch_with_provider_setup(
        base_args(findings, db.clone()),
        Some(&config),
        Some(Arc::clone(&gate) as GateRef),
        install_test_embedders,
        move |_| {
            setup_called_in_closure.store(true, std::sync::atomic::Ordering::SeqCst);
            Ok(())
        },
    )
    .await
    .expect_err("the operation-specific gate must refuse the direct-store batch");

    assert!(
        err.to_string().contains(CODE_FINDINGS_INGEST_GATE_VERB),
        "typed refusal must name the governed batch operation: {err}"
    );
    assert!(
        !setup_called.load(std::sync::atomic::Ordering::SeqCst),
        "gate denial must occur before the direct-write section begins"
    );

    {
        let requests = gate.requests.lock().expect("gate requests lock");
        assert_eq!(
            requests.len(),
            1,
            "one batch must make one gate consultation"
        );
        let request = &requests[0];
        assert_eq!(request.verb, CODE_FINDINGS_INGEST_GATE_VERB);
        assert_eq!(request.args["record_counts"]["entities"], 1);
        assert_eq!(request.args["record_counts"]["notes"], 1);
        assert_eq!(request.args["record_counts"]["edges"], 1);
    }

    let backend = StorageBackend::sqlite_for_test(&db).expect("open denied-ingest database");
    let sql = backend.sql();
    let mut reader = sql.reader().await.expect("acquire denied-ingest reader");
    for table in ["entities", "notes", "graph_edges"] {
        let count = reader
            .query_scalar(SqlStatement {
                sql: format!("SELECT COUNT(*) FROM {table}"),
                params: vec![],
                label: Some(format!("count denied-ingest {table}")),
            })
            .await
            .expect("count denied-ingest rows");
        assert!(
            matches!(count, Some(SqlValue::Integer(0))),
            "gate denial must leave {table} empty, got {count:?}"
        );
    }

    let event = only_findings_ingest_event(&db, &config).await;
    assert_eq!(event.outcome, khive_storage::EventOutcome::Denied);
    assert_eq!(event.verb, CODE_FINDINGS_INGEST_GATE_VERB);
    assert_eq!(event.payload["decision"], "deny");
}

#[serial]
#[tokio::test]
async fn code_ingest_batch_gate_allow_persists_success_audit_event() {
    if crate::test_process::run_in_child() {
        return;
    }

    let tmp = tempfile::TempDir::new().expect("temp dir");
    let selected = selected_pack_names();
    let packs: Vec<&str> = selected.iter().map(String::as_str).collect();
    let _packs = PacksEnvGuard::pin(&packs);
    let findings = write_valid_findings(tmp.path());
    let db = tmp.path().join("gate-allowed.db");
    let config = write_test_config_with_packs(tmp.path(), &packs);
    let gate = Arc::new(AllowFindingsIngestGate);

    let report = super::code_ingest_batch_with_provider_setup(
        base_args(findings, db.clone()),
        Some(&config),
        Some(gate as GateRef),
        install_test_embedders,
        |_| Ok(()),
    )
    .await
    .expect("an allowing gate must let the batch proceed");

    assert_eq!(report.entities_created, 1);
    assert_eq!(report.notes_created, 1);
    assert_eq!(report.edges_created, 1);

    let event = only_findings_ingest_event(&db, &config).await;
    assert_eq!(event.outcome, khive_storage::EventOutcome::Success);
    assert_eq!(event.verb, CODE_FINDINGS_INGEST_GATE_VERB);
    assert_eq!(event.payload["decision"], "allow");
}

#[serial]
#[tokio::test]
async fn code_ingest_batch_gate_error_precedes_setup_and_record_writes() {
    if crate::test_process::run_in_child() {
        return;
    }

    let tmp = tempfile::TempDir::new().expect("temp dir");
    let selected = selected_pack_names();
    let packs: Vec<&str> = selected.iter().map(String::as_str).collect();
    let _packs = PacksEnvGuard::pin(&packs);
    let findings = write_valid_findings(tmp.path());
    let db = tmp.path().join("gate-errored.db");
    let config = write_test_config_with_packs(tmp.path(), &packs);
    let gate = Arc::new(ErroringFindingsIngestGate);
    let setup_called = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let setup_called_in_closure = Arc::clone(&setup_called);

    let err = super::code_ingest_batch_with_provider_setup(
        base_args(findings, db.clone()),
        Some(&config),
        Some(gate as GateRef),
        install_test_embedders,
        move |_| {
            setup_called_in_closure.store(true, std::sync::atomic::Ordering::SeqCst);
            Ok(())
        },
    )
    .await
    .expect_err("a gate backend failure must refuse the direct-store batch");

    assert!(
        err.to_string().contains(CODE_FINDINGS_INGEST_GATE_VERB),
        "gate-unavailable refusal must name the governed batch operation: {err}"
    );
    assert!(
        !setup_called.load(std::sync::atomic::Ordering::SeqCst),
        "gate error must occur before the direct-write section begins"
    );

    let backend = StorageBackend::sqlite_for_test(&db).expect("open errored-ingest database");
    let sql = backend.sql();
    let mut reader = sql.reader().await.expect("acquire errored-ingest reader");
    for table in ["entities", "notes", "graph_edges"] {
        let count = reader
            .query_scalar(SqlStatement {
                sql: format!("SELECT COUNT(*) FROM {table}"),
                params: vec![],
                label: Some(format!("count errored-ingest {table}")),
            })
            .await
            .expect("count errored-ingest rows");
        assert!(
            matches!(count, Some(SqlValue::Integer(0))),
            "gate unavailability must leave {table} empty, got {count:?}"
        );
    }

    let event = only_findings_ingest_event(&db, &config).await;
    assert_eq!(event.outcome, khive_storage::EventOutcome::Error);
    assert_eq!(event.verb, CODE_FINDINGS_INGEST_GATE_VERB);
    assert_eq!(event.payload["decision"], "gate_unavailable");
}

const TOMBSTONE_WITNESS: i64 = 1_772_812_800_000_000;

fn mapped_batch(findings: &Path) -> CodeIngestBatch {
    let bytes = std::fs::read(findings).expect("read findings fixture");
    ingest_findings_json(
        &bytes,
        CodeIngestOptions {
            namespace: "local",
            observed_at: Utc::now(),
            source_run: Some("test-run"),
        },
    )
    .expect("map valid findings fixture")
}

async fn soft_delete_mapped_batch(db: &Path, batch: &CodeIngestBatch) {
    let backend = StorageBackend::sqlite_for_test(db).expect("open tombstone writer");
    let sql = backend.sql();
    let mut writer = sql.writer().await.expect("acquire tombstone writer");

    let rows = [
        (
            "entities",
            SqlValue::Uuid(batch.entities[0].id),
            "soft-delete mapped entity",
        ),
        (
            "notes",
            SqlValue::Uuid(batch.notes[0].id),
            "soft-delete mapped note",
        ),
        (
            "graph_edges",
            SqlValue::Uuid(uuid::Uuid::from(batch.edges[0].id)),
            "soft-delete mapped edge",
        ),
    ];

    for (table, id, label) in rows {
        // Every entity update must advance the entity's version by one.
        let version = if table == "entities" {
            ", version = version + 1"
        } else {
            ""
        };
        let changed = writer
            .execute(SqlStatement {
                sql: format!("UPDATE {table} SET deleted_at = ?1{version} WHERE id = ?2"),
                params: vec![SqlValue::Integer(TOMBSTONE_WITNESS), id],
                label: Some(label.to_string()),
            })
            .await
            .expect("soft-delete mapped row");
        assert_eq!(changed, 1, "fixture must tombstone exactly one {table} row");
    }
}

/// Read back the three tombstone markers through an ordinary writable
/// backend's reader connection. The read-only constructor is not usable
/// here: it refuses a database whose WAL `-shm` sidecar is still
/// writable, and this fixture's earlier ingest and tombstone writers
/// legitimately leave that sidecar behind. The production dry-run path
/// satisfies that guard by snapshot-copying and freezing sidecars; this
/// assertion needs only three scalar reads on the live fixture file.
async fn assert_mapped_batch_remains_tombstoned(db: &Path, batch: &CodeIngestBatch) {
    let backend = StorageBackend::sqlite_for_test(db).expect("open tombstone reader");
    let sql = backend.sql();
    let mut reader = sql.reader().await.expect("acquire tombstone reader");

    let rows = [
        ("entities", SqlValue::Uuid(batch.entities[0].id)),
        ("notes", SqlValue::Uuid(batch.notes[0].id)),
        (
            "graph_edges",
            SqlValue::Uuid(uuid::Uuid::from(batch.edges[0].id)),
        ),
    ];

    for (table, id) in rows {
        let marker = reader
            .query_scalar(SqlStatement {
                sql: format!("SELECT deleted_at FROM {table} WHERE id = ?1"),
                params: vec![id],
                label: Some(format!("read mapped {table} tombstone")),
            })
            .await
            .expect("read mapped tombstone");
        assert!(
            matches!(&marker, Some(SqlValue::Integer(value)) if *value == TOMBSTONE_WITNESS),
            "re-ingest must preserve the exact {table} tombstone marker, got {marker:?}"
        );
    }
}

#[serial]
#[tokio::test]
async fn code_ingest_creates_once_then_skips_on_rerun() {
    if crate::test_process::run_in_child() {
        return;
    }

    let tmp = tempfile::TempDir::new().expect("temp dir");
    let findings = write_valid_findings(tmp.path());
    let db = tmp.path().join("scratch.db");

    let first = code_ingest_batch(base_args(findings.clone(), db.clone()))
        .await
        .expect("first ingest must succeed");
    assert_eq!(first.entities_created, 1);
    assert_eq!(first.notes_created, 1);
    assert_eq!(first.edges_created, 1);
    assert_eq!(first.entities_skipped_existing, 0);
    assert_eq!(first.notes_skipped_existing, 0);
    assert_eq!(first.edges_skipped_existing, 0);

    let second = code_ingest_batch(base_args(findings, db))
        .await
        .expect("re-ingesting the same sweep must succeed");
    assert_eq!(
        second.notes_created, 0,
        "content-derived ids must make a re-ingest a no-op, not a duplicate write"
    );
    assert_eq!(second.notes_skipped_existing, 1);
    assert_eq!(second.entities_skipped_existing, 1);
    assert_eq!(second.edges_skipped_existing, 1);
}

#[serial]
#[tokio::test]
async fn code_ingest_never_reactivates_consumed_tombstone_ids() {
    if crate::test_process::run_in_child() {
        return;
    }

    let tmp = tempfile::TempDir::new().expect("temp dir");
    let findings = write_valid_findings(tmp.path());
    let db = tmp.path().join("tombstones.db");
    let batch = mapped_batch(&findings);

    code_ingest_batch(base_args(findings.clone(), db.clone()))
        .await
        .expect("initial ingest must succeed");
    soft_delete_mapped_batch(&db, &batch).await;
    assert_mapped_batch_remains_tombstoned(&db, &batch).await;

    let mut dry_args = base_args(findings.clone(), db.clone());
    dry_args.dry_run = true;
    let dry = code_ingest_batch(dry_args)
        .await
        .expect("dry-run over tombstones must succeed");
    assert!(dry.dry_run);
    assert_eq!(dry.entities_created, 0);
    assert_eq!(dry.entities_skipped_existing, 1);
    assert_eq!(dry.notes_created, 0);
    assert_eq!(dry.notes_skipped_existing, 1);
    assert_eq!(dry.edges_created, 0);
    assert_eq!(dry.edges_skipped_existing, 1);
    assert_mapped_batch_remains_tombstoned(&db, &batch).await;

    let real = code_ingest_batch(base_args(findings, db.clone()))
        .await
        .expect("real re-ingest over tombstones must succeed");
    assert!(!real.dry_run);
    assert_eq!(real.entities_created, 0);
    assert_eq!(real.entities_skipped_existing, 1);
    assert_eq!(real.notes_created, 0);
    assert_eq!(real.notes_skipped_existing, 1);
    assert_eq!(real.edges_created, 0);
    assert_eq!(real.edges_skipped_existing, 1);
    assert_mapped_batch_remains_tombstoned(&db, &batch).await;
}

#[serial]
#[tokio::test]
async fn code_ingest_with_no_queue_writes_does_not_warn_on_drain() {
    if crate::test_process::run_in_child() {
        return;
    }

    let _write_queue_env = WriteQueueEnvGuard::unset();
    let tmp = tempfile::TempDir::new().expect("temp dir");
    let findings = write_valid_findings(tmp.path());
    let db = tmp.path().join("no_queue_writes.db");

    code_ingest_batch(base_args(findings.clone(), db.clone()))
        .await
        .expect("initial ingest must succeed");

    let capture = Capture::default();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(MakeCapture(capture.clone()))
        .with_ansi(false)
        .finish();
    let guard = tracing::subscriber::set_default(subscriber);
    let report = code_ingest_batch(base_args(findings, db))
        .await
        .expect("all-skipped ingest must succeed");
    drop(guard);

    assert_eq!(report.entities_created, 0);
    assert_eq!(report.notes_created, 0);
    assert_eq!(report.edges_created, 0);
    let log = String::from_utf8_lossy(&capture.0.lock().unwrap()).to_string();
    assert!(
        !log.contains("writer-task JoinHandle"),
        "an ingest with no queue-routed writes must not warn at drain time: {log}"
    );
}

#[serial]
#[tokio::test]
async fn code_ingest_dry_run_writes_nothing() {
    if crate::test_process::run_in_child() {
        return;
    }

    let tmp = tempfile::TempDir::new().expect("temp dir");
    let findings = write_valid_findings(tmp.path());
    let db = tmp.path().join("scratch.db");

    let mut args = base_args(findings, db.clone());
    args.dry_run = true;
    let report = code_ingest_batch(args)
        .await
        .expect("dry-run must validate successfully");
    assert!(report.dry_run);
    assert_eq!(
        report.notes_created, 1,
        "dry-run still reports what would be created"
    );

    assert_eq!(
        finding_note_count(&db).await,
        0,
        "a dry run must never persist the finding note"
    );
}

#[serial]
#[tokio::test]
async fn code_ingest_rejects_invalid_document_before_any_write() {
    if crate::test_process::run_in_child() {
        return;
    }

    let tmp = tempfile::TempDir::new().expect("temp dir");
    let path = tmp.path().join("bad.json");
    std::fs::write(
        &path,
        r#"{
                "audit": {
                    "date": "2026-07-11",
                    "scope": "x",
                    "repo": "r",
                    "branch": "b",
                    "commit": "c",
                    "standards_file": "s"
                },
                "findings": [
                    {"id": "F-002", "title": "bad", "severity": "high", "confidence": "low"}
                ]
            }"#,
    )
    .expect("write invalid fixture");
    let db = tmp.path().join("scratch.db");

    let err = code_ingest_batch(base_args(path, db.clone()))
        .await
        .expect_err("missing failure_scenario for a high-severity finding must be rejected");
    assert!(
        err.to_string().contains("failed validation"),
        "error must name the failing document: {err}"
    );
    assert_eq!(
        finding_note_count(&db).await,
        0,
        "whole-document validation must reject the sweep before any finding note is written"
    );
}

#[serial]
#[tokio::test]
async fn code_ingest_dry_run_against_nonexistent_db_creates_no_file() {
    if crate::test_process::run_in_child() {
        return;
    }

    let tmp = tempfile::TempDir::new().expect("temp dir");
    let findings = write_valid_findings(tmp.path());
    let db = tmp.path().join("does-not-exist.db");
    assert!(!db.exists());

    let mut args = base_args(findings, db.clone());
    args.dry_run = true;
    let report = code_ingest_batch(args).await.expect("dry-run must succeed");
    assert!(report.dry_run);
    assert_eq!(report.entities_created, 1);
    assert_eq!(report.notes_created, 1);
    assert_eq!(report.edges_created, 1);
    assert!(
        !db.exists(),
        "a dry run against a nonexistent db path must not create it"
    );
}

#[serial]
#[tokio::test]
async fn code_ingest_dry_run_against_existing_db_does_not_mutate_it() {
    if crate::test_process::run_in_child() {
        return;
    }

    let tmp = tempfile::TempDir::new().expect("temp dir");
    let findings = write_valid_findings(tmp.path());
    let db = tmp.path().join("scratch.db");

    // Populate the db for real first so it exists on disk.
    code_ingest_batch(base_args(findings.clone(), db.clone()))
        .await
        .expect("initial ingest must succeed");
    let bytes_before = std::fs::read(&db).expect("read db bytes before dry run");

    let mut args = base_args(findings, db.clone());
    args.dry_run = true;
    let report = code_ingest_batch(args)
        .await
        .expect("dry-run against an existing db must succeed");
    assert!(report.dry_run);
    assert_eq!(
        report.entities_skipped_existing, 1,
        "the record from the prior real ingest must be reported as already existing"
    );
    assert_eq!(report.notes_skipped_existing, 1);
    assert_eq!(report.edges_skipped_existing, 1);

    let bytes_after = std::fs::read(&db).expect("read db bytes after dry run");
    assert_eq!(
        bytes_before, bytes_after,
        "a dry run against an existing db must not change a single byte of it"
    );
}

/// The contract the writer-task drain in `code_ingest_batch` exists to
/// provide, pinned as its own test: a real ingest's RETURN implies the
/// database file state is settled. Without the drain, the pool's writer
/// task exits asynchronously after the last `WriterTaskHandle` clone
/// drops, and its connection's close-time WAL checkpoint moves the file
/// bytes after `code_ingest_batch` has already returned — which is the
/// race the sibling dry-run byte test used to lose. That test passing
/// is a consequence of this contract, not a substitute for it.
#[serial]
#[tokio::test]
async fn code_ingest_return_implies_settled_file_state() {
    if crate::test_process::run_in_child() {
        return;
    }

    // Pin the queue default: with the variable unset, a file-backed pool
    // resolves the write queue ON, so this test exercises the writer-task
    // drain rather than silently passing through the queue-off path an
    // ambient KHIVE_WRITE_QUEUE=0 would select. (#[serial] guards the
    // env mutation.)
    let _write_queue_env = WriteQueueEnvGuard::unset();
    let tmp = tempfile::TempDir::new().expect("temp dir");
    let findings = write_valid_findings(tmp.path());
    let db = tmp.path().join("settled.db");

    code_ingest_batch(base_args(findings, db.clone()))
        .await
        .expect("real ingest must succeed");

    // Every connection — the pool's synchronous ones and the writer
    // task's own — must be closed by the time the call returns, so
    // SQLite's last-close checkpoint has already run and removed the
    // WAL sidecars.
    let wal_path = wal_sidecar_path(&db);
    let shm_path = shm_sidecar_path(&db);
    assert!(
        !wal_path.exists(),
        "ingest return must imply the -wal sidecar was checkpointed and removed"
    );
    assert!(
        !shm_path.exists(),
        "ingest return must imply the -shm sidecar was removed"
    );

    let bytes_at_return = std::fs::read(&db).expect("read db at the return boundary");

    // Give any (incorrectly) still-pending async writer a generous
    // window: if the writer task were still alive past the return
    // boundary, its close-time checkpoint would move these bytes.
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;

    let bytes_later = std::fs::read(&db).expect("re-read db after the settle window");
    assert_eq!(
        bytes_at_return, bytes_later,
        "no byte of the database may move after code_ingest_batch has returned"
    );
}

/// The `-shm` sidecar path SQLite uses alongside a WAL-mode database file.
fn shm_sidecar_path(db_path: &std::path::Path) -> PathBuf {
    let mut name = db_path.as_os_str().to_owned();
    name.push("-shm");
    PathBuf::from(name)
}

#[serial]
#[tokio::test]
async fn code_ingest_dry_run_against_existing_wal_db_leaves_sidecars_untouched() {
    if crate::test_process::run_in_child() {
        return;
    }

    let tmp = tempfile::TempDir::new().expect("temp dir");
    let findings = write_valid_findings(tmp.path());
    let db = tmp.path().join("wal_scratch.db");

    // Populate the db for real first so it exists on disk in WAL mode.
    code_ingest_batch(base_args(findings.clone(), db.clone()))
        .await
        .expect("initial ingest must succeed");

    // Hold a live writer connection open across the dry run below, with
    // one uncheckpointed write on it, so the target's `-wal`/`-shm`
    // sidecars are guaranteed present with real content going into the
    // Dry run of the "existing WAL database" scenario
    // reproduced against (e.g. a live daemon holding the db open while
    // an admin separately runs `code-ingest --dry-run`).
    let pin = StorageBackend::sqlite_for_test(&db).expect("open pin backend");
    {
        let sql = pin.sql();
        let mut writer = sql.writer().await.expect("pin writer");
        writer
            .execute_script(
                "CREATE TABLE IF NOT EXISTS wal_pin_probe(x INTEGER); \
                     INSERT INTO wal_pin_probe VALUES (1);"
                    .to_string(),
            )
            .await
            .expect("pin write to keep the wal open");
    }

    let wal_path = wal_sidecar_path(&db);
    let shm_path = shm_sidecar_path(&db);
    assert!(
        wal_path.exists(),
        "expected a live -wal sidecar before dry-run"
    );
    assert!(
        shm_path.exists(),
        "expected a live -shm sidecar before dry-run"
    );

    let db_before = std::fs::read(&db).expect("read db before dry run");
    let wal_before = std::fs::read(&wal_path).expect("read -wal before dry run");
    let shm_before = std::fs::read(&shm_path).expect("read -shm before dry run");

    let mut args = base_args(findings, db.clone());
    args.dry_run = true;
    let report = code_ingest_batch(args)
        .await
        .expect("dry-run against an existing WAL db must succeed");
    assert!(report.dry_run);

    assert!(
        wal_path.exists(),
        "the existing -wal sidecar must not disappear"
    );
    assert!(
        shm_path.exists(),
        "the existing -shm sidecar must not disappear"
    );

    let db_after = std::fs::read(&db).expect("read db after dry run");
    let wal_after = std::fs::read(&wal_path).expect("read -wal after dry run");
    let shm_after = std::fs::read(&shm_path).expect("read -shm after dry run");

    assert_eq!(
        db_before, db_after,
        "dry-run must not touch the main db file"
    );
    assert_eq!(
        wal_before, wal_after,
        "dry-run must not touch the existing -wal sidecar"
    );
    assert_eq!(
        shm_before, shm_after,
        "dry-run must not touch the existing -shm sidecar"
    );

    drop(pin);
}

#[serial]
#[tokio::test]
async fn code_ingest_rejects_secret_bearing_evidence_before_any_write() {
    if crate::test_process::run_in_child() {
        return;
    }

    let tmp = tempfile::TempDir::new().expect("temp dir");
    let path = tmp.path().join("secret.json");
    std::fs::write(
        &path,
        r#"{
                "audit": {
                    "date": "2026-07-11",
                    "scope": "khive-pack-code",
                    "repo": "ohdearquant/khive",
                    "branch": "feat/adr085-code-ingest-admin",
                    "commit": "abc1234",
                    "standards_file": "docs/standards.md"
                },
                "findings": [
                    {
                        "id": "F-003",
                        "title": "Example finding carrying a leaked credential",
                        "severity": "high",
                        "confidence": "high",
                        "failure_scenario": "A scanner captured a live AWS key in evidence.",
                        "evidence": "AKIAFAKEKEY1234567890",
                        "impact": "credential AKIAFAKEKEY1234567890 must never persist verbatim"
                    }
                ]
            }"#,
    )
    .expect("write secret-bearing fixture");
    let db = tmp.path().join("scratch.db");

    let err = code_ingest_batch(base_args(path, db.clone()))
        .await
        .expect_err("a secret-shaped evidence value must be rejected before any write");
    assert!(
        err.to_string().to_lowercase().contains("secret"),
        "error must name the secret-gate rejection: {err}"
    );
    assert!(
        !db.exists(),
        "rejecting a secret-bearing document must leave the db path untouched"
    );
}

#[test]
fn preflight_secret_gate_rejects_reserved_key_on_entity_properties() {
    let tmp = tempfile::TempDir::new().expect("temp dir");
    let findings = write_valid_findings(tmp.path());
    let mut batch = mapped_batch(&findings);
    let mut props = batch.entities[0]
        .properties
        .clone()
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default();
    props.insert(
        "khive:secret_gate".to_string(),
        serde_json::json!("exempted:content-sha256-manifest-v1"),
    );
    batch.entities[0].properties = Some(serde_json::Value::Object(props));

    let err = preflight_secret_gate(&batch)
        .expect_err("a caller-supplied reserved key on an entity must be rejected");
    assert!(
        err.to_string().contains("khive:secret_gate") && err.to_string().contains("runtime-owned"),
        "error must name the reservation rejection: {err}"
    );
}

#[test]
fn preflight_secret_gate_rejects_reserved_key_on_note_properties() {
    let tmp = tempfile::TempDir::new().expect("temp dir");
    let findings = write_valid_findings(tmp.path());
    let mut batch = mapped_batch(&findings);
    let mut props = batch.notes[0]
        .properties
        .clone()
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default();
    props.insert(
        "khive:secret_gate".to_string(),
        serde_json::json!("exempted:content-sha256-manifest-v1"),
    );
    batch.notes[0].properties = Some(serde_json::Value::Object(props));

    let err = preflight_secret_gate(&batch)
        .expect_err("a caller-supplied reserved key on a note must be rejected");
    assert!(
        err.to_string().contains("khive:secret_gate") && err.to_string().contains("runtime-owned"),
        "error must name the reservation rejection: {err}"
    );
}

#[tokio::test]
async fn direct_ingest_writers_reject_reserved_properties_before_storage() {
    if crate::test_process::run_in_child() {
        return;
    }

    let tmp = tempfile::TempDir::new().expect("temp dir");
    let findings = write_valid_findings(tmp.path());
    let mut batch = mapped_batch(&findings);
    let runtime = KhiveRuntime::new(RuntimeConfig {
        db_path: Some(tmp.path().join("direct-writers.db")),
        ..RuntimeConfig::no_embeddings()
    })
    .expect("open migrated isolated runtime");
    let backend = runtime.backend();
    let entities = backend.entities().expect("entity store");
    let notes = backend.notes().expect("note store");

    let mut entity = batch.entities.remove(0);
    let entity_properties = entity
        .properties
        .get_or_insert_with(|| serde_json::json!({}))
        .as_object_mut()
        .expect("entity properties object");
    entity_properties.insert("khive:secret_gate".into(), serde_json::json!("forged"));
    let entity_error = prepare_ingest_entity(&entity, "entity")
        .expect_err("the entity writer's preparation must reject the reserved key");
    assert!(entity_error.to_string().contains("khive:secret_gate"));
    assert!(entities.get_entity(entity.id).await.unwrap().is_none());
    entity
        .properties
        .as_mut()
        .unwrap()
        .as_object_mut()
        .unwrap()
        .remove("khive:secret_gate");
    let token = runtime
        .authorize(Namespace::parse(&entity.namespace).unwrap())
        .unwrap();
    let prepared = prepare_ingest_entity(&entity, "entity").unwrap();
    persist_ingest_entity(&runtime, &token, prepared)
        .await
        .expect("the ordinary entity candidate must persist");
    assert!(entities.get_entity(entity.id).await.unwrap().is_some());

    let mut note = batch.notes.remove(0);
    let note_properties = note
        .properties
        .get_or_insert_with(|| serde_json::json!({}))
        .as_object_mut()
        .expect("note properties object");
    note_properties.insert("khive:secret_gate".into(), serde_json::json!("forged"));
    let note_error = persist_ingest_note(notes.as_ref(), &note)
        .await
        .expect_err("the note writer must reject the reserved key");
    assert!(note_error.to_string().contains("khive:secret_gate"));
    assert!(notes.get_note(note.id).await.unwrap().is_none());
    note.properties
        .as_mut()
        .unwrap()
        .as_object_mut()
        .unwrap()
        .remove("khive:secret_gate");
    persist_ingest_note(notes.as_ref(), &note)
        .await
        .expect("the ordinary note candidate must persist");
    assert!(notes.get_note(note.id).await.unwrap().is_some());
}

#[serial]
#[tokio::test]
async fn code_ingest_fails_loud_when_code_pack_not_configured() {
    if crate::test_process::run_in_child() {
        return;
    }

    let tmp = tempfile::TempDir::new().expect("temp dir");
    let findings = write_valid_findings(tmp.path());
    let db = tmp.path().join("scratch.db");

    let prior = std::env::var("KHIVE_PACKS").ok();
    // SAFETY: `#[tokio::test]` gives each test its own single-threaded
    // runtime, but process env is still global across the test binary;
    // this mirrors the same accepted pattern (and its safety rationale)
    // used by `default_config_packs_loads_all_production_packs` in
    // `khive-runtime/src/runtime.rs`, restored in a `finally`-style tail.
    unsafe {
        std::env::set_var("KHIVE_PACKS", "kg");
    }
    let result = code_ingest_batch(base_args(findings, db.clone())).await;
    unsafe {
        match &prior {
            Some(v) => std::env::set_var("KHIVE_PACKS", v),
            None => std::env::remove_var("KHIVE_PACKS"),
        }
    }

    let err = result.expect_err("a pack set without `code` must be rejected");
    assert!(
        err.to_string().contains("code"),
        "error must name the missing `code` pack: {err}"
    );
    assert!(
        !db.exists(),
        "rejecting a misconfigured pack set must leave the db path untouched"
    );
}

#[serial]
#[tokio::test]
async fn code_ingest_entity_vector_uses_canonical_body_field_label() {
    if crate::test_process::run_in_child() {
        return;
    }

    let tmp = tempfile::TempDir::new().expect("temp dir");
    let findings = write_valid_findings(tmp.path());
    let db = tmp.path().join("scratch.db");

    code_ingest_batch_with_runtime_setup(base_args(findings, db.clone()), |runtime| {
        let model_names = runtime.registered_embedding_model_names();
        assert!(
            !model_names.is_empty(),
            "test requires at least one configured embedding model"
        );
        Ok(())
    })
    .await
    .expect("ingest must succeed");

    let config = write_empty_test_config(tmp.path());
    let cfg = resolve_runtime_config(RuntimeConfigInputs {
        db: Some(db.to_str().expect("utf8 path")),
        config: Some(&config),
        namespace: Namespace::parse("local").expect("valid namespace"),
        namespace_explicit: true,
        actor_explicit: false,
        no_embed: false,
        packs: None,
        brain_profile: None,
    })
    .expect("resolve runtime config");
    let runtime = KhiveRuntime::new(cfg).expect("runtime");
    let sql = runtime.sql();
    let mut reader = sql.reader().await.expect("reader");
    let tables = reader
        .query_all(SqlStatement {
            sql: "SELECT name FROM sqlite_master WHERE type='table' AND name LIKE 'vec_%'"
                .to_string(),
            params: vec![],
            label: None,
        })
        .await
        .expect("list vec tables");
    assert!(
        !tables.is_empty(),
        "expected at least one vector table after ingest"
    );

    // sqlite-vec creates companion/shadow tables (e.g. `_info`, vec0
    // virtual-table internals) alongside the real vector row table, so a
    // bare `LIKE 'vec_%'` sweep must tolerate tables that don't carry a
    // `field` column rather than assuming every match is a row table.
    let mut saw_entity_row = false;
    for table in &tables {
        let table_name = match table.get("name") {
            Some(SqlValue::Text(s)) => s.clone(),
            other => panic!("unexpected table name column: {other:?}"),
        };
        let Ok(rows) = reader
            .query_all(SqlStatement {
                sql: format!("SELECT field FROM {table_name} WHERE kind = 'entity'"),
                params: vec![],
                label: None,
            })
            .await
        else {
            continue;
        };
        for row in rows {
            if let Some(SqlValue::Text(field)) = row.get("field") {
                assert_eq!(
                    field, "entity.body",
                    "entity vector metadata must use the canonical 'entity.body' field \
                         label to match khive-runtime/src/operations.rs, got {field:?}"
                );
                saw_entity_row = true;
            }
        }
    }
    assert!(saw_entity_row, "expected at least one entity vector row");
}

#[serial]
#[tokio::test]
async fn code_ingest_reports_actual_embedding_truncation_by_model() {
    if crate::test_process::run_in_child() {
        return;
    }

    let tmp = tempfile::TempDir::new().expect("temp dir");
    let findings = write_valid_findings(tmp.path());
    let db = tmp.path().join("scratch.db");

    let mut document: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&findings).expect("read findings fixture"))
            .expect("parse findings fixture");
    // Finding-note embeddings use the canonical `title: impact` content,
    // while evidence remains structured properties only.
    document["findings"][0]["impact"] = serde_json::Value::String("x".repeat(MAX_TEXT_BYTES + 1));
    std::fs::write(
        &findings,
        serde_json::to_vec(&document).expect("serialize long findings fixture"),
    )
    .expect("write long findings fixture");

    let report = code_ingest_batch_with_runtime_setup(base_args(findings, db), |_| Ok(()))
        .await
        .expect("ingest with bounded embedding input must succeed");

    assert!(
        !report.truncation_by_model.is_empty(),
        "configured models that received embeddings must appear in the report"
    );
    assert!(
        report
            .truncation_by_model
            .values()
            .any(|truncation| { truncation.truncated > 0 && truncation.discarded_bytes > 0 }),
        "the report must reflect the long finding content actually bounded by an embedder: \
             {:?}",
        report.truncation_by_model
    );
}

/// The drain-finalization matrix, tested through the extracted
/// `settle_writer_drain` with synthetic JoinHandles: the real writer
/// task never produces a join ERROR (every documented failure mode —
/// op panic, commit failure, poisoned connection — is caught inside the
/// request wrapper or exits the task normally; see writer_task.rs's
/// `run_writer_task`), and a real drain TIMEOUT would need to exceed the
/// 30s production bound, so those two success-path arms are not
/// constructible end-to-end with standing infra. The arms below pin the
/// contract the production drain relies on.
fn ok_report() -> CodeIngestReport {
    CodeIngestReport {
        dry_run: false,
        ..CodeIngestReport::default()
    }
}

/// 3(b): a join ERROR after a successful ingest surfaces as a bail whose
/// message names the writer task.
#[tokio::test]
async fn settle_writer_drain_join_error_after_success_bails_naming_writer_task() {
    let join = tokio::spawn(async {
        panic!("synthetic writer task explosion");
    });
    let err = settle_writer_drain(
        Ok(ok_report()),
        Some(join),
        std::time::Duration::from_secs(5),
    )
    .await
    .expect_err("a panicked writer task must fail the settled-file contract");
    let msg = err.to_string();
    assert!(
        msg.contains("writer task terminated abnormally after ingest completed"),
        "the error must name the writer task: {msg}"
    );
}

/// 3(c): a drain TIMEOUT after a successful ingest bails — pinning the
/// current fail-loud behavior (report discarded, JoinHandle consumed by
/// `timeout()` so the task detaches; see the bail-site doc comment).
#[tokio::test]
async fn settle_writer_drain_timeout_after_success_bails() {
    let join = tokio::spawn(std::future::pending::<()>());
    let err = settle_writer_drain(
        Ok(ok_report()),
        Some(join),
        std::time::Duration::from_millis(50),
    )
    .await
    .expect_err("an undrained writer task must fail the settled-file contract");
    let msg = err.to_string();
    assert!(
        msg.contains("did not drain within"),
        "the error must name the drain timeout: {msg}"
    );
}

/// 3(a) unit half: when the ingest itself failed, the PRIMARY ingest
/// error is what surfaces — a join error on the drain is logged, not
/// substituted.
#[tokio::test]
async fn settle_writer_drain_failed_ingest_error_survives_join_error() {
    let join = tokio::spawn(async {
        panic!("synthetic writer task explosion");
    });
    let primary: Result<CodeIngestReport> = Err(anyhow::anyhow!("primary ingest failure"));
    let err = settle_writer_drain(primary, Some(join), std::time::Duration::from_secs(5))
        .await
        .expect_err("the primary ingest error must surface");
    assert_eq!(err.to_string(), "primary ingest failure");
}

/// 3(a) unit half: same for a drain timeout on the failure path — the
/// ingest error is primary, the timeout is logged only.
#[tokio::test]
async fn settle_writer_drain_failed_ingest_error_survives_timeout() {
    let join = tokio::spawn(std::future::pending::<()>());
    let primary: Result<CodeIngestReport> = Err(anyhow::anyhow!("primary ingest failure"));
    let err = settle_writer_drain(primary, Some(join), std::time::Duration::from_millis(50))
        .await
        .expect_err("the primary ingest error must surface");
    assert_eq!(err.to_string(), "primary ingest failure");
}

/// Clean-drain passthrough: a settled task returns the report unchanged,
/// and a missing handle (queue off / never spawned) is a no-op.
#[tokio::test]
async fn settle_writer_drain_clean_passes_report_through() {
    let join = tokio::spawn(async {});
    let out = settle_writer_drain(
        Ok(ok_report()),
        Some(join),
        std::time::Duration::from_secs(5),
    )
    .await
    .expect("clean drain must pass the report through");
    assert!(!out.dry_run);
    let out = settle_writer_drain(Ok(ok_report()), None, std::time::Duration::from_secs(5))
        .await
        .expect("no handle means nothing to await");
    assert!(!out.dry_run);
}

/// 2: the already-taken arm of `take_writer_task_join_or_warn` — a
/// file-backed, queue-enabled pool whose JoinHandle was already taken
/// must get `None` back AND a loud warning naming the contract gap.
#[serial]
#[tokio::test]
async fn take_writer_task_join_or_warn_already_taken_warns_loudly() {
    if crate::test_process::run_in_child() {
        return;
    }

    // The helper reads the resolved config only, but the pool's
    // `PoolConfig::default()` reads KHIVE_WRITE_QUEUE at construction, so
    // pin the variable unset to get the file-backed queue-ON default.
    let _write_queue_env = WriteQueueEnvGuard::unset();

    let dir = tempfile::TempDir::new().expect("temp dir");
    let pool = khive_db::ConnectionPool::new(khive_db::PoolConfig {
        path: Some(dir.path().join("already_taken.db")),
        ..khive_db::PoolConfig::for_test()
    })
    .expect("file-backed pool should open");
    assert!(
        pool.write_queue_active(),
        "unset preference on a file-backed pool must resolve the queue ON"
    );
    pool.writer_task_handle()
        .expect("runtime is present")
        .expect("queue-ON file-backed pool must spawn");
    let taken = pool
        .take_writer_task_join()
        .expect("the first take must return the handle");

    // Capture the tracing output of the second (already-taken) attempt.
    let capture = Capture::default();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(MakeCapture(capture.clone()))
        .with_ansi(false)
        .finish();
    let guard = tracing::subscriber::set_default(subscriber);
    let second = take_writer_task_join_or_warn(&pool);
    drop(guard);

    assert!(
        second.is_none(),
        "the one-shot take must yield None once the handle is gone"
    );
    let log = String::from_utf8_lossy(&capture.0.lock().unwrap()).to_string();
    assert!(
        log.contains("JoinHandle was stored but is absent"),
        "the already-taken arm must warn loudly about the drain contract gap: {log}"
    );

    // Clean exit: await the taken handle (drop the pool first so the
    // writer task's last handle clone goes and the task can exit).
    drop(pool);
    tokio::time::timeout(std::time::Duration::from_secs(5), taken)
        .await
        .expect("writer task must exit once every handle clone is dropped")
        .expect("writer task must not panic");
}

/// 3(a) end-to-end half: a real ingest that fails mid-write still drains
/// the writer task before returning, and the PRIMARY ingest error — not
/// any drain outcome — is what surfaces. A `BEFORE INSERT` trigger on
/// `notes` is installed in `runtime_setup` so the entity writes land
/// (spawning the writer task) and the finding-note upsert then fails.
/// (A trigger, not `DROP TABLE`: `notes_for_namespace` re-runs
/// `ensure_notes_schema` on every store acquisition, which would silently
/// heal a dropped table — see crates/khive-db/src/backend.rs:229-230.)
#[serial]
#[tokio::test]
async fn code_ingest_failed_ingest_still_drains_and_surfaces_primary_error() {
    if crate::test_process::run_in_child() {
        return;
    }

    let _write_queue_env = WriteQueueEnvGuard::unset();

    let tmp = tempfile::TempDir::new().expect("temp dir");
    let findings = write_valid_findings(tmp.path());
    let db = tmp.path().join("failed_ingest_drain.db");

    let err = code_ingest_batch_with_runtime_setup(base_args(findings, db.clone()), |runtime| {
        // Sabotage AFTER migrations but BEFORE any store is acquired:
        // entity writes succeed through the writer task, then the
        // finding-note INSERT trips the trigger and fails the ingest.
        let writer = runtime
            .backend()
            .pool()
            .try_writer()
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        writer
            .autocommit(|conn| {
                Ok(conn.execute_batch(
                    "CREATE TRIGGER code_ingest_test_block_notes \
                     BEFORE INSERT ON notes \
                     BEGIN SELECT RAISE(ABORT, 'synthetic notes insert failure'); END",
                )?)
            })
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        Ok(())
    })
    .await
    .expect_err("ingest into a trigger-blocked notes table must fail");

    let msg = err.to_string();
    assert!(
        msg.contains("synthetic notes insert failure"),
        "the PRIMARY ingest error (the notes write) must surface, got: {msg}"
    );
    assert!(
        !msg.contains("writer task did not drain")
            && !msg.contains("writer task terminated abnormally"),
        "a drain problem must not mask the primary ingest error: {msg}"
    );

    // Drain proof: every connection — the pool's and the writer task's —
    // is closed by return time, so SQLite's last-close checkpoint has
    // removed the WAL sidecar even though the ingest failed mid-batch.
    assert!(
        !wal_sidecar_path(&db).exists(),
        "a failed ingest must still drain the writer task and settle the file"
    );
    assert!(!shm_sidecar_path(&db).exists());
}

/// Query the persisted `finding` note count for a scratch db, independent
/// of any in-process `CodeIngestReport`, proving what was actually
/// written to storage rather than trusting the report alone.
async fn finding_note_count(db: &std::path::Path) -> u64 {
    let config = write_empty_test_config(
        db.parent()
            .expect("scratch database must have a parent directory"),
    );
    let cfg = resolve_runtime_config(RuntimeConfigInputs {
        db: Some(db.to_str().expect("utf8 path")),
        config: Some(&config),
        namespace: Namespace::parse("local").expect("valid namespace"),
        namespace_explicit: true,
        actor_explicit: false,
        no_embed: false,
        packs: None,
        brain_profile: None,
    })
    .expect("resolve runtime config");
    let runtime = KhiveRuntime::new(cfg).expect("runtime");
    let token = runtime
        .authorize(runtime.config().default_namespace.clone())
        .expect("authorize");
    runtime
        .notes(&token)
        .expect("notes store")
        .count_notes("local", Some("finding"))
        .await
        .expect("count notes")
}
