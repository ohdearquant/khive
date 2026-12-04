use super::{
    close_sync_runtime, run_sync_with_engines, with_extension_suffix, PreviousTarget, SyncReport,
    SYNC_STAGE_SETUP_SQL,
};
use chrono::{DateTime, Utc};
use khive_runtime::config::sanitize_key;
use khive_runtime::engine_config::EngineConfig;
use khive_runtime::{KhiveRuntime, Namespace, RuntimeConfig};
use khive_storage::{SqlStatement, SqlValue, VectorRecord, VectorSearchRequest};
use khive_types::SubstrateKind;
use serde_json::json;
use std::fs;
use std::path::{Path, PathBuf};
use tempfile::TempDir;
use uuid::Uuid;

const NAMESPACE: &str = "sync-vectors";
const PRIMARY: &str = "all-minilm-l6-v2";
const SECONDARY: &str = "bge-small-en-v1.5";

fn engine(name: &str) -> EngineConfig {
    EngineConfig {
        name: name.into(),
        weight: 1.0,
        dims: None,
    }
}

struct Fixture {
    repo: TempDir,
    db: PathBuf,
    engines: Vec<EngineConfig>,
}

impl Fixture {
    fn new(models: &[&str]) -> Self {
        let repo = TempDir::new().unwrap();
        let db = repo.path().join("output.db");
        Self {
            repo,
            db,
            engines: models.iter().map(|name| engine(name)).collect(),
        }
    }

    fn write_snapshot(&self, rows: &[(u128, &str, &str)]) {
        let root = self.repo.path().join(".khive/kg");
        fs::create_dir_all(&root).unwrap();
        let entities = rows
            .iter()
            .map(|(id, name, tag)| {
                json!({
                    "id": Uuid::from_u128(*id),
                    "kind": "concept",
                    "name": name,
                    "tags": [tag],
                })
                .to_string()
                    + "\n"
            })
            .collect::<String>();
        fs::write(root.join("entities.ndjson"), entities).unwrap();
    }

    async fn sync(&self) -> anyhow::Result<SyncReport> {
        run_sync_with_engines(self.repo.path(), &self.db, NAMESPACE, self.engines.clone()).await
    }

    fn runtime_config(&self) -> RuntimeConfig {
        RuntimeConfig {
            db_path: Some(self.db.clone()),
            engines: Some(self.engines.clone()),
            default_namespace: Namespace::parse(NAMESPACE).unwrap(),
            ..RuntimeConfig::no_embeddings()
        }
    }

    fn runtime(&self) -> KhiveRuntime {
        KhiveRuntime::new(self.runtime_config()).unwrap()
    }
}

fn write_time() -> DateTime<Utc> {
    DateTime::parse_from_rfc3339("2000-01-02T03:04:05.123456Z")
        .unwrap()
        .with_timezone(&Utc)
}

async fn seed(
    runtime: &KhiveRuntime,
    model: &str,
    id: u128,
    namespace: &str,
    rendered: Option<&str>,
) {
    let token = runtime
        .authorize(Namespace::parse(namespace).unwrap())
        .unwrap();
    let proof = runtime.audited_document_model(model).unwrap().unwrap();
    let mut embedding = vec![-0.0; proof.dimensions()];
    embedding[0] = 1.0;
    let summary = runtime
        .vectors_for_model(&token, model)
        .unwrap()
        .insert_batch(vec![VectorRecord {
            subject_id: Uuid::from_u128(id),
            kind: SubstrateKind::Entity,
            namespace: namespace.into(),
            field: "entity.body".into(),
            embedding_model: Some(model.into()),
            vectors: vec![embedding],
            text_fingerprint: rendered.map(|text| proof.fingerprint(text)),
            updated_at: write_time(),
        }])
        .await
        .unwrap();
    assert_eq!(
        (summary.attempted, summary.affected, summary.failed),
        (1, 1, 0)
    );
}

async fn embedding_blob(runtime: &KhiveRuntime, model: &str, id: u128) -> Vec<u8> {
    let sql = runtime.sql();
    let mut reader = sql.reader().await.unwrap();
    let table = format!("vec_{}", sanitize_key(model));
    let result = reader
        .query_scalar(SqlStatement::new(
            format!("SELECT embedding FROM {table} WHERE namespace = ?1 AND subject_id = ?2"),
            vec![
                SqlValue::Text(NAMESPACE.into()),
                SqlValue::Text(Uuid::from_u128(id).to_string()),
            ],
        ))
        .await
        .unwrap();
    let Some(SqlValue::Blob(bytes)) = result else {
        panic!("expected a stored embedding BLOB for {model}, got {result:?}");
    };
    bytes
}

fn mutate_old(path: &Path, sql: &str) {
    let conn = rusqlite::Connection::open(path).unwrap();
    conn.execute_batch(sql).unwrap();
    drop(conn);
    super::refuse_target_sidecars(path).unwrap();
}

fn assert_counts(report: &SyncReport, entities: usize, carry: usize, missing: usize, bare: usize) {
    assert_eq!(report.entities, entities);
    assert_eq!(report.vectors_carried, carry, "verified carried pairs");
    assert_eq!(report.vectors_embedded, 0);
    assert_eq!(report.vectors_missing, missing);
    assert_eq!(report.entities_without_vectors, bare);
}

#[tokio::test]
async fn sync_carries_only_live_verified_entity_model_pairs() {
    let f = Fixture::new(&[PRIMARY, SECONDARY]);
    f.write_snapshot(&[
        (1, "Keep text", "before"),
        (2, "Old text", "old"),
        (3, "Unknown proof", "old"),
        (4, "Wrong digest", "old"),
        (5, "Removed entity", "old"),
        (6, "Foreign vector", "old"),
    ]);
    let fresh = f.sync().await.unwrap();
    assert_counts(&fresh, 6, 0, 12, 6);
    assert!(matches!(fresh.previous_target, PreviousTarget::Absent));

    let old = f.runtime();
    for model in [PRIMARY, SECONDARY] {
        seed(&old, model, 1, NAMESPACE, Some("Keep text")).await;
    }
    seed(&old, PRIMARY, 2, NAMESPACE, Some("Old text")).await;
    seed(&old, PRIMARY, 3, NAMESPACE, None).await;
    seed(&old, PRIMARY, 4, NAMESPACE, Some("Wrong digest")).await;
    seed(&old, PRIMARY, 5, NAMESPACE, Some("Removed entity")).await;
    seed(&old, PRIMARY, 6, "foreign", Some("Foreign vector")).await;
    let old_blobs = [
        embedding_blob(&old, PRIMARY, 1).await,
        embedding_blob(&old, SECONDARY, 1).await,
    ];
    close_sync_runtime(old).await.unwrap();

    mutate_old(
        &f.db,
        &format!(
            "UPDATE vector_provenance SET embedding_digest = printf('%064d', 0) WHERE subject_id = '{}'",
            Uuid::from_u128(4)
        ),
    );
    let ann_root = with_extension_suffix(&f.db, ".ann");
    fs::create_dir(&ann_root).unwrap();
    fs::write(ann_root.join("prior-generation"), b"derived").unwrap();

    f.write_snapshot(&[
        (1, "Keep text", "metadata-changed"),
        (2, "New text", "old"),
        (3, "Unknown proof", "old"),
        (4, "Wrong digest", "old"),
        (6, "Foreign vector", "old"),
        (7, "New entity", "new"),
    ]);
    // A second unchanged resync must still retain the same read-only evidence.
    for _ in 0..2 {
        let report = f.sync().await.unwrap();
        assert_counts(&report, 6, 2, 10, 5);
        assert!(matches!(report.previous_target, PreviousTarget::Readable));
        assert!(!ann_root.exists());
        let current = KhiveRuntime::new_readonly(f.runtime_config()).unwrap();
        let token = current
            .authorize(Namespace::parse(NAMESPACE).unwrap())
            .unwrap();
        for (model, blob) in [PRIMARY, SECONDARY].into_iter().zip(&old_blobs) {
            assert_eq!(&embedding_blob(&current, model, 1).await, blob);
            let store = current.vectors_for_model(&token, model).unwrap();
            let id = Uuid::from_u128(1);
            let evidence = store.provenance(id).await.unwrap().unwrap();
            assert_eq!(evidence.field, "entity.body");
            assert_eq!(evidence.embedding_model, model);
            assert_eq!(evidence.updated_at, Some(write_time()));
            let proof = current.audited_document_model(model).unwrap().unwrap();
            assert_eq!(
                evidence.text_fingerprint,
                Some(proof.fingerprint("Keep text"))
            );

            let vector = khive_storage::decode_f32_native(blob).unwrap();
            let hits = store
                .search(VectorSearchRequest {
                    query_vectors: vec![vector],
                    top_k: 10,
                    namespace: Some(NAMESPACE.into()),
                    kind: Some(SubstrateKind::Entity),
                    embedding_model: Some(model.into()),
                    filter: None,
                    backend_hints: None,
                })
                .await
                .unwrap();
            assert_eq!(
                hits.iter().map(|hit| hit.subject_id).collect::<Vec<_>>(),
                [id]
            );
        }
    }
}

#[tokio::test]
async fn sync_unreadable_prior_reports_zero_carry_and_keeps_no_model_row_count() {
    let f = Fixture::new(&[]);
    f.write_snapshot(&[(1, "Imported entity", "tag")]);
    fs::write(&f.db, b"unreadable prior sqlite data").unwrap();
    let report = f.sync().await.unwrap();
    assert_counts(&report, 1, 0, 0, 1);
    assert!(
        matches!(report.previous_target, PreviousTarget::Unavailable { ref reason } if !reason.is_empty())
    );
    assert!(matches!(
        f.sync().await.unwrap().previous_target,
        PreviousTarget::Readable
    ));
}

#[tokio::test]
async fn sync_prior_read_failure_discards_partial_vector_carry() {
    let f = Fixture::new(&[PRIMARY, SECONDARY]);
    let neighbor = f.repo.path().join(".khive-sync-unrelated");
    fs::create_dir(&neighbor).unwrap();
    fs::write(neighbor.join("marker"), b"unrelated scope").unwrap();
    f.write_snapshot(&[(1, "Keep text", "old")]);
    f.sync().await.unwrap();
    let old = f.runtime();
    for model in [PRIMARY, SECONDARY] {
        seed(&old, model, 1, NAMESPACE, Some("Keep text")).await;
    }
    close_sync_runtime(old).await.unwrap();

    let table = format!("vec_{}", sanitize_key(SECONDARY));
    mutate_old(
        &f.db,
        &format!("DROP TABLE {table}; CREATE TABLE {table}(subject_id TEXT)"),
    );
    let report = f.sync().await.unwrap();
    assert_counts(&report, 1, 0, 2, 1);
    assert!(
        matches!(report.previous_target, PreviousTarget::Unavailable { ref reason } if reason.contains("embedding"))
    );
    let remaining_stages = fs::read_dir(f.repo.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .filter(|name| name.to_string_lossy().starts_with(".khive-sync-"))
        .collect::<Vec<_>>();
    assert_eq!(
        remaining_stages,
        [neighbor.file_name().unwrap().to_os_string()]
    );
    assert_eq!(
        fs::read(neighbor.join("marker")).unwrap(),
        b"unrelated scope"
    );
}

#[tokio::test]
async fn sync_refuses_carry_from_inactive_or_different_model_identity() {
    for change in [
        "status = 'archived'",
        "key_version = 'other'",
        "output_dim = dim / 2",
    ] {
        let f = Fixture::new(&[PRIMARY]);
        f.write_snapshot(&[(1, "Keep text", "tag")]);
        f.sync().await.unwrap();
        let old = f.runtime();
        seed(&old, PRIMARY, 1, NAMESPACE, Some("Keep text")).await;
        close_sync_runtime(old).await.unwrap();

        mutate_old(
            &f.db,
            &format!("UPDATE _embedding_models SET {change} WHERE engine_name = '{PRIMARY}'"),
        );
        let report = f.sync().await.unwrap();
        assert_counts(&report, 1, 0, 1, 1);
        assert!(matches!(report.previous_target, PreviousTarget::Readable));
    }
}

#[tokio::test]
async fn sync_prepublication_failure_preserves_old_graph_and_vectors() {
    let f = Fixture::new(&[PRIMARY]);
    f.write_snapshot(&[(1, "Keep text", "old")]);
    f.sync().await.unwrap();
    let old = f.runtime();
    seed(&old, PRIMARY, 1, NAMESPACE, Some("Keep text")).await;
    close_sync_runtime(old).await.unwrap();
    super::refuse_target_sidecars(&f.db).unwrap();
    let before = fs::read(&f.db).unwrap();

    let ann_root = with_extension_suffix(&f.db, ".ann");
    fs::write(&ann_root, b"ordinary file outside ANN ownership").unwrap();
    f.write_snapshot(&[(1, "Keep text", "new"), (2, "New entity", "new")]);
    let error = f.sync().await.unwrap_err();
    assert!(error.to_string().contains("not a directory"), "{error:#}");
    assert_eq!(before, fs::read(&f.db).unwrap());
    assert_eq!(
        fs::read(ann_root).unwrap(),
        b"ordinary file outside ANN ownership"
    );
}

#[tokio::test]
async fn sync_settles_staging_after_graph_or_vector_write_refusal() {
    for (script, refusal) in [
        (
            "CREATE TRIGGER fixture_entity_refusal BEFORE INSERT ON entities
             BEGIN SELECT RAISE(ABORT, 'fixture entity write refused'); END",
            "fixture entity write refused",
        ),
        (
            "CREATE TRIGGER fixture_vector_refusal BEFORE INSERT ON vector_provenance
             BEGIN SELECT RAISE(ABORT, 'fixture vector write refused'); END",
            "fixture vector write refused",
        ),
    ] {
        let f = Fixture::new(&[PRIMARY]);
        f.write_snapshot(&[(1, "Keep text", "old")]);
        f.sync().await.unwrap();
        let old = f.runtime();
        seed(&old, PRIMARY, 1, NAMESPACE, Some("Keep text")).await;
        close_sync_runtime(old).await.unwrap();
        let prior = fs::read(&f.db).unwrap();

        f.write_snapshot(&[(1, "Keep text", "new"), (2, "New entity", "new")]);
        let error = SYNC_STAGE_SETUP_SQL
            .scope(script, f.sync())
            .await
            .unwrap_err();
        let diagnostic = format!("{error:#}");
        assert!(diagnostic.contains(refusal), "{diagnostic}");
        assert_eq!(fs::read(&f.db).unwrap(), prior);
        super::refuse_target_sidecars(&f.db).unwrap();
        let stages = fs::read_dir(f.repo.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .filter(|name| name.to_string_lossy().starts_with(".khive-sync-"))
            .collect::<Vec<_>>();
        assert!(
            stages.is_empty(),
            "unexpected staging after {refusal}: {stages:?}"
        );
    }
}
