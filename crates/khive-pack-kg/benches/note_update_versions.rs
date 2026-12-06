//! Cost of one note update against the length of the note's version history.
//!
//! For each history length N, a fresh file-backed store gets one note with N
//! versions, written through the `update` verb the way a client writes them.
//! Then one content update and one properties-only update are timed through
//! the same verb, and the store's size on disk is read. Each N prints one JSON
//! row: the first, median and minimum of `--samples` such pairs (default 5,
//! each pair adding two versions), the database and write-ahead log sizes the
//! closed store left, the database size after a checkpoint, and the row count of
//! every ordinary table, which shows where a longer history lands.
//! Revision text has a fixed-width number. Properties retain the numeric
//! `measured_at_version` and add compensating padding, so both payload sizes
//! stay constant across histories and samples. Startup assertions check decimal
//! boundaries before opening a store; the header reports both byte sizes.
//!
//! Each N runs twice: once as built, and once with 10,000 more rows in the
//! ANN write log before the timed updates (`ann_write_log_backlog` in the
//! row). Nothing in the process drains that log; a server's index worker does.
//! The seeded rows copy the log row the note's last content update wrote, as
//! 10,000 more content updates of the note would leave them, so the backlog
//! row set differs from the first in the log's length alone.
//!
//! The store runs the configuration a default server ships with: one
//! embedding engine (`all-minilm-l6-v2`), full-text indexing, and the runtime
//! audit sink. No daemon is involved; the registry is built in process.
//!
//! ```text
//! cargo bench -p khive-pack-kg --bench note_update_versions
//! cargo bench -p khive-pack-kg --bench note_update_versions -- --stub-embedder
//! ```
//!
//! The first form loads the real model during the build step (creating the
//! note embeds it), so the timed updates see a warm model; like the server, it
//! downloads the model's weights when they are not in the local model cache. `--stub-embedder` swaps in a constant-vector engine under
//! the same model name, for a machine without the model files. It isolates the
//! storage cost from inference. Without `--bench` (a test run of the target),
//! only N of 1 and 2 run, on the stub, with a backlog of 3 rows.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use khive_pack_kg::KgPack;
use khive_runtime::{
    EmbedderProvider, KhiveRuntime, Namespace, RuntimeConfig, RuntimeResult, VerbRegistry,
    VerbRegistryBuilder, WalCeilingSource,
};
use khive_storage::{SqlStatement, SqlValue};
use lattice_embed::{EmbedError, EmbeddingModel, EmbeddingService};
use serde_json::{json, Value};

const ACTOR: &str = "benchmark:kg";
const MODEL: &str = "all-minilm-l6-v2";
const DIMS: usize = 384;
const HISTORIES: [usize; 4] = [1, 50, 150, 500];
const SMOKE_HISTORIES: [usize; 2] = [1, 2];
const BACKLOGS: [usize; 2] = [0, 10_000];
const SMOKE_BACKLOGS: [usize; 2] = [0, 3];
const SAMPLES: usize = 5;
// Every usize on supported 32/64-bit targets fits this many decimal digits.
const REVISION_WIDTH: usize = 20;
const BODY: &str = "The retrieval service keeps a curated note for each design decision, and \
    the note is revised as the decision changes. Each revision records what changed, why it \
    changed, which measurements support it, and which earlier statement it replaces. Readers \
    search these notes by text and by meaning, so every revision is indexed for both. The \
    history is kept so that an earlier revision can be read back and compared with the \
    current one, and so that a revision written in error can be restored.";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Embedder {
    Model,
    Stub,
}

impl Embedder {
    fn label(self) -> &'static str {
        match self {
            Self::Model => "model",
            Self::Stub => "stub",
        }
    }
}

struct Stub;

#[async_trait]
impl EmbeddingService for Stub {
    async fn embed(
        &self,
        texts: &[String],
        _model: EmbeddingModel,
    ) -> Result<Vec<Vec<f32>>, EmbedError> {
        Ok(texts
            .iter()
            .map(|_| vec![1.0 / (DIMS as f32).sqrt(); DIMS])
            .collect())
    }

    fn supports_model(&self, _model: EmbeddingModel) -> bool {
        true
    }

    fn name(&self) -> &'static str {
        "note-update-versions-stub"
    }
}

#[async_trait]
impl EmbedderProvider for Stub {
    fn name(&self) -> &str {
        MODEL
    }

    fn dimensions(&self) -> usize {
        DIMS
    }

    async fn build(&self) -> RuntimeResult<Arc<dyn EmbeddingService>> {
        Ok(Arc::new(Stub))
    }
}

/// The text of one version. Every version differs, so no version is served
/// from the embedding cache. Padding keeps the text size independent of history.
fn revision(version: usize) -> String {
    format!("{BODY} Revision {version:0REVISION_WIDTH$} of the measured note.")
}

fn measured_properties(version: usize) -> Value {
    json!({
        "measured_at_version": version,
        "revision_padding": "0".repeat(REVISION_WIDTH - version.to_string().len()),
    })
}

/// Pure fixture control, shared by smoke and measured runs before any storage work.
fn assert_fixture_sizes() {
    let text_bytes = revision(1).len();
    let properties_bytes = serde_json::to_vec(&measured_properties(1)).unwrap().len();
    for version in [
        1,
        9,
        10,
        49,
        50,
        99,
        100,
        149,
        150,
        499,
        500,
        999,
        1000,
        usize::MAX,
    ] {
        assert_eq!(revision(version).len(), text_bytes, "revision {version}");
        let properties = measured_properties(version);
        assert_eq!(properties["measured_at_version"], json!(version));
        assert_eq!(
            serde_json::to_vec(&properties).unwrap().len(),
            properties_bytes,
            "properties at revision {version}",
        );
        if version != 1 {
            assert_ne!(revision(version), revision(1));
            assert_ne!(properties, measured_properties(1));
        }
    }
}

/// One store holding one note with a given number of versions.
struct VersionedNote {
    dir: tempfile::TempDir,
    runtime: KhiveRuntime,
    registry: VerbRegistry,
    id: String,
    versions: usize,
    backlog: usize,
}

impl VersionedNote {
    async fn build(versions: usize, backlog: usize, embedder: Embedder) -> Self {
        assert!(versions >= 1);
        let dir = tempfile::tempdir().expect("store directory");
        let mut config = RuntimeConfig::no_embeddings();
        config.db_path = Some(dir.path().join("khive.db"));
        config.volume_lock_dir = Some(dir.path().join("volume-locks"));
        config.embedding_model = Some(EmbeddingModel::AllMiniLmL6V2);
        config.actor_id = Some(ACTOR.into());
        config.default_namespace = Namespace::local();
        config.visible_namespaces.clear();
        config.allowed_outbound_namespaces.clear();
        config.packs = vec!["kg".into()];
        config.credentials.clear();
        config.visibility_receipts = None;
        config.mounts.clear();
        config.events_split = None;
        config.brain_profile = None;
        config.brain = Default::default();
        config.wal_ceiling_bytes = 0;
        config.wal_ceiling_configured_bytes = 0;
        config.wal_ceiling_source = WalCeilingSource::Default;
        config.wal_ceiling_env_raw = None;
        let runtime = KhiveRuntime::new(config).expect("file-backed runtime");
        assert_eq!(runtime.registered_embedding_model_names(), [MODEL]);
        if embedder == Embedder::Stub {
            runtime
                .try_register_embedder(Stub)
                .expect("replace the model before first use");
        }
        let mut builder = VerbRegistryBuilder::new();
        builder.with_actor_id(Some(ACTOR.into()));
        builder.with_default_namespace("local");
        builder
            .with_runtime_event_store(&runtime)
            .expect("runtime audit sink");
        builder.register(KgPack::new(runtime.clone()));
        let registry = builder.build().expect("KG registry");
        runtime.install_edge_rules(registry.all_edge_rules());

        let created = registry
            .dispatch(
                "create",
                json!({"kind": "note", "note_kind": "observation", "content": revision(1)}),
            )
            .await
            .expect("create the note");
        let id = created["id"].as_str().expect("note id").to_owned();
        for version in 2..=versions {
            let row = registry
                .dispatch(
                    "update",
                    json!({"id": id, "kind": "note", "content": revision(version)}),
                )
                .await
                .expect("write one version");
            assert_eq!(row["version"], version, "{row}");
        }
        if backlog > 0 {
            let mut writer = runtime.sql().writer().await.expect("sql writer");
            let seeded = writer
                .execute(SqlStatement::new(
                    "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < ?1) \
                     INSERT INTO ann_write_log \
                     (namespace, embedding_model, kind, field, subject_id, op) \
                     SELECT last.namespace, last.embedding_model, last.kind, last.field, \
                     last.subject_id, 'upsert' FROM n, \
                     (SELECT * FROM ann_write_log WHERE subject_id = ?2 \
                     ORDER BY seq DESC LIMIT 1) AS last"
                        .to_owned(),
                    vec![
                        SqlValue::Integer(backlog as i64),
                        SqlValue::Text(id.clone()),
                    ],
                ))
                .await
                .expect("seed the undrained write log");
            assert_eq!(seeded, backlog as u64, "the note's log row is copied");
        }
        Self {
            dir,
            runtime,
            registry,
            id,
            versions,
            backlog,
        }
    }

    async fn timed_update(&self, params: Value) -> (Duration, Value) {
        let start = Instant::now();
        let row = self.registry.dispatch("update", params).await;
        let elapsed = start.elapsed();
        (elapsed, row.expect("timed update"))
    }

    /// Times `samples` pairs of updates, a content update then a properties-only
    /// update, each pair adding two versions to the history.
    async fn measure(self, embedder: Embedder, build: Duration, samples: usize) -> Value {
        let versions = self.versions;
        let backlog = self.backlog;
        let mut content = Vec::with_capacity(samples);
        let mut properties = Vec::with_capacity(samples);
        let mut version = versions;
        for _ in 0..samples {
            version += 1;
            let text = revision(version);
            let (elapsed, row) = self
                .timed_update(json!({"id": self.id, "kind": "note", "content": text}))
                .await;
            assert_eq!(row["version"], version, "{row}");
            content.push(elapsed);
            version += 1;
            let (elapsed, row) = self
                .timed_update(
                    json!({"id": self.id, "kind": "note", "properties": measured_properties(version)}),
                )
                .await;
            assert_eq!(row["version"], version, "{row}");
            assert_eq!(row["content"], text, "{row}");
            assert_eq!(row["properties"], measured_properties(version), "{row}");
            assert_eq!(
                serde_json::to_vec(&row["properties"]).unwrap().len(),
                serde_json::to_vec(&measured_properties(1)).unwrap().len(),
                "stored properties must retain the fixed-size fixture",
            );
            properties.push(elapsed);
        }

        self.registry
            .shutdown_audit_batch()
            .await
            .expect("drain the audit rows");
        let path = self.dir.path().to_path_buf();
        let Self {
            dir,
            runtime,
            registry,
            ..
        } = self;
        drop(registry);
        drop(runtime);
        let database = path.join("khive.db");
        let db = file_bytes(&database);
        let wal = file_bytes(&path.join("khive.db-wal"));
        let store = tree_bytes(&path);
        let (checkpointed, rows) = checkpoint_and_count(&database);
        drop(dir);
        json!({
            "versions": versions,
            "ann_write_log_backlog": backlog,
            "embedder": embedder.label(),
            "build_seconds": build.as_secs_f64(),
            "content_update_us": summary(&content),
            "properties_update_us": summary(&properties),
            "db_bytes": db,
            "wal_bytes": wal,
            "store_bytes": store,
            "db_bytes_checkpointed": checkpointed,
            "rows": rows,
        })
    }
}

/// The first sample (the one update a reader asks about), the median and the
/// minimum, in microseconds.
fn summary(samples: &[Duration]) -> Value {
    let us = |d: &Duration| d.as_secs_f64() * 1e6;
    let mut sorted = samples.to_vec();
    sorted.sort_unstable();
    json!({
        "first": us(&samples[0]),
        "median": us(&sorted[sorted.len() / 2]),
        "min": us(&sorted[0]),
    })
}

/// Checkpoint the closed store's write-ahead log into the database file and
/// count the rows of every ordinary table, so the size and the rows show where
/// a longer history lands. Virtual tables are skipped: reading them needs
/// their modules; their shadow tables are ordinary tables and are counted.
fn checkpoint_and_count(database: &Path) -> (u64, Value) {
    let conn = rusqlite::Connection::open(database).expect("open the closed store");
    conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| {
        row.get::<_, i64>(0)
    })
    .expect("checkpoint the store");
    let names: Vec<String> = {
        let mut statement = conn
            .prepare(
                "SELECT name FROM sqlite_master WHERE type = 'table' \
                 AND sql NOT LIKE 'CREATE VIRTUAL TABLE%' ORDER BY name",
            )
            .expect("list tables");
        let names = statement
            .query_map([], |row| row.get(0))
            .expect("read table names")
            .collect::<Result<_, _>>()
            .expect("table names");
        names
    };
    let mut rows = serde_json::Map::new();
    for name in names {
        let count: i64 = conn
            .query_row(&format!("SELECT count(*) FROM \"{name}\""), [], |row| {
                row.get(0)
            })
            .expect("count rows");
        if count > 0 {
            rows.insert(name, json!(count));
        }
    }
    drop(conn);
    (file_bytes(database), Value::Object(rows))
}

fn file_bytes(path: &Path) -> u64 {
    std::fs::metadata(path).map(|m| m.len()).unwrap_or(0)
}

fn tree_bytes(path: &Path) -> u64 {
    let mut total = 0;
    let mut pending: Vec<PathBuf> = vec![path.to_path_buf()];
    while let Some(dir) = pending.pop() {
        for entry in std::fs::read_dir(&dir).expect("read the store directory") {
            let entry = entry.expect("store directory entry");
            let meta = entry.metadata().expect("store entry metadata");
            if meta.is_dir() {
                pending.push(entry.path());
            } else {
                total += meta.len();
            }
        }
    }
    total
}

fn main() {
    assert_fixture_sizes();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let bench = args.iter().any(|arg| arg == "--bench");
    let embedder = if !bench || args.iter().any(|arg| arg == "--stub-embedder") {
        Embedder::Stub
    } else {
        Embedder::Model
    };
    let histories: &[usize] = if bench { &HISTORIES } else { &SMOKE_HISTORIES };
    let backlogs: &[usize] = if bench { &BACKLOGS } else { &SMOKE_BACKLOGS };
    let samples = match args.iter().position(|arg| arg == "--samples") {
        Some(at) => args
            .get(at + 1)
            .and_then(|value| value.parse::<usize>().ok())
            .filter(|&value| value >= 1)
            .expect("--samples takes a whole number of 1 or more"),
        None => SAMPLES,
    };
    let executor = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("executor");
    println!(
        "{}",
        json!({
            "scenario": "note_update_versions",
            "embedding_engines": [MODEL],
            "embedder": embedder.label(),
            "text_bytes": revision(1).len(),
            "properties_bytes": serde_json::to_vec(&measured_properties(1)).unwrap().len(),
            "histories": histories,
            "ann_write_log_backlogs": backlogs,
            "samples": samples,
            "timing": "one dispatch of the update verb, wall clock, after the history is built; first is the first update on the built history, and each sample pair adds two versions",
        })
    );
    for &versions in histories {
        for &backlog in backlogs {
            let row = executor.block_on(async {
                let start = Instant::now();
                let note = VersionedNote::build(versions, backlog, embedder).await;
                let build = start.elapsed();
                note.measure(embedder, build, samples).await
            });
            println!("{row}");
        }
    }
}
