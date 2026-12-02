//! Tests for `engine_retire`. Every store here is a scratch file built by the test.

use std::path::PathBuf;
use std::time::Duration;

use rusqlite::{params, Connection};

use crate::engine_retire::{self, RetireError};

struct Store {
    _dir: tempfile::TempDir,
    path: PathBuf,
}

impl Store {
    fn new() -> Self {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("retire.db");
        let store = Self { _dir: dir, path };
        let conn = store.conn();
        for ddl in [
            crate::migrations::EMBEDDING_MODELS_DDL,
            crate::migrations::ANN_WRITE_LOG_DDL,
            crate::migrations::ANN_CONSUMER_PENDING_DDL,
            crate::migrations::VECTOR_PROVENANCE_DDL,
        ] {
            conn.execute_batch(ddl).expect("fixture ddl");
        }
        store
    }

    fn conn(&self) -> Connection {
        crate::extension::ensure_extensions_loaded();
        Connection::open(&self.path).expect("open fixture")
    }

    fn register(&self, engine: &str, model: &str, status: &str) {
        self.conn()
            .execute(
                "INSERT INTO _embedding_models \
                 (id, engine_name, model_id, key_version, dim, output_dim, status, \
                  activated_at, superseded_at, superseded_by, canonical_key, created_at) \
                 VALUES (randomblob(16), ?1, ?2, 'v1', 2, NULL, ?3, 1, NULL, NULL, ?4, 1)",
                params![
                    engine,
                    model,
                    status,
                    format!("{engine}:{model}:{status}").into_bytes()
                ],
            )
            .expect("register engine");
    }

    /// Write `n` vectors for `engine` with the rows a vector write leaves
    /// beside them: provenance keyed by the table, and write-log and consumer
    /// rows carrying `logged_as`.
    fn vectors(&self, engine: &str, logged_as: &str, n: usize) {
        let key = engine_retire::vector_table_key(engine);
        let mut conn = self.conn();
        conn.execute_batch(&format!(
            "CREATE VIRTUAL TABLE IF NOT EXISTS vec_{key} USING vec0(\
             subject_id TEXT PRIMARY KEY, namespace TEXT NOT NULL, kind TEXT NOT NULL, \
             field TEXT NOT NULL, embedding_model TEXT NOT NULL, \
             embedding float[2] distance_metric=cosine)"
        ))
        .expect("vector table");
        let tx = conn.transaction().expect("fixture transaction");
        for i in 0..n {
            let subject = format!("{engine}-{i}");
            tx.execute(
                &format!(
                    "INSERT INTO vec_{key} \
                     (subject_id, namespace, kind, field, embedding_model, embedding) \
                     VALUES (?1, 'local', 'entity', 'body', ?2, ?3)"
                ),
                params![subject, logged_as, format!("[{}, 1.0]", i + 1)],
            )
            .expect("vector row");
            tx.execute(
                "INSERT INTO vector_provenance (model_key, subject_id, namespace, embedding_digest) \
                 VALUES (?1, ?2, 'local', ?3)",
                params![key, subject, "a".repeat(64)],
            )
            .expect("provenance row");
            tx.execute(
                "INSERT INTO ann_write_log (namespace, embedding_model, kind, field, subject_id, op) \
                 VALUES ('local', ?1, 'entity', 'body', ?2, 'upsert')",
                params![logged_as, subject],
            )
            .expect("write log row");
        }
        tx.execute(
            "INSERT OR IGNORE INTO ann_consumer_watermark \
             (consumer, namespace, embedding_model, watermark) VALUES ('kg', 'local', ?1, 0)",
            params![logged_as],
        )
        .expect("watermark row");
        tx.execute(
            "INSERT OR IGNORE INTO ann_consumer_pending \
             (consumer, namespace, embedding_model, registered_at_us) VALUES ('kg', 'local', ?1, 1)",
            params![logged_as],
        )
        .expect("pending row");
        tx.commit().expect("fixture commit");
    }

    fn count(&self, sql: &str) -> i64 {
        self.conn()
            .query_row(sql, [], |row| row.get(0))
            .unwrap_or_else(|error| panic!("{sql}: {error}"))
    }

    fn table_exists(&self, name: &str) -> bool {
        self.count(&format!(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = '{name}'"
        )) == 1
    }

    fn status(&self, engine: &str) -> String {
        self.conn()
            .query_row(
                "SELECT group_concat(status) FROM _embedding_models WHERE engine_name = ?1",
                params![engine],
                |row| row.get(0),
            )
            .expect("status")
    }
}

fn names(engines: &[&str]) -> Vec<String> {
    engines.iter().map(|name| name.to_string()).collect()
}

fn apply(store: &Store, engines: &[&str]) -> Result<engine_retire::RetireReport, RetireError> {
    engine_retire::apply(&store.path, &names(engines), Duration::from_secs(5))
}

#[test]
fn apply_removes_exactly_what_the_plan_counted_and_frees_its_pages() {
    let store = Store::new();
    store.register("alpha", "alpha-model", "active");
    store.register("beta", "beta-model", "active");
    store.vectors("alpha", "alpha", 1500);
    store.vectors("beta", "beta", 3);

    let plan = engine_retire::plan(&store.path, &names(&["alpha"])).expect("plan");
    assert_eq!(plan.len(), 1);
    let alpha = &plan[0];
    assert_eq!(alpha.vector_table, "vec_alpha");
    assert!(alpha.vector_table_exists);
    assert_eq!(
        (
            alpha.vectors,
            alpha.registry_rows,
            alpha.provenance_rows,
            alpha.write_log_rows,
            alpha.consumer_rows
        ),
        (1500, 1, 1500, 1500, 2)
    );
    assert_eq!(alpha.model_names, names(&["alpha", "alpha-model"]));
    assert!(alpha.shared_model_names.is_empty());
    // The plan wrote nothing.
    assert!(store.table_exists("vec_alpha"));
    assert_eq!(store.status("alpha"), "active");
    assert_eq!(
        store.count("SELECT COUNT(*) FROM ann_write_log WHERE embedding_model = 'alpha'"),
        1500
    );

    let report = apply(&store, &["alpha"]).expect("apply");
    assert_eq!(report.engines, plan, "the apply recounts the same rows");
    assert!(!store.table_exists("vec_alpha"));
    assert_eq!(store.status("alpha"), "archived");
    assert_eq!(
        store.count(
            "SELECT COUNT(*) FROM _embedding_models \
             WHERE engine_name = 'alpha' AND superseded_at IS NULL"
        ),
        0
    );
    for (sql, alpha_left) in [
        (
            "SELECT COUNT(*) FROM vector_provenance WHERE model_key = 'alpha'",
            0,
        ),
        (
            "SELECT COUNT(*) FROM ann_write_log WHERE embedding_model = 'alpha'",
            0,
        ),
        (
            "SELECT COUNT(*) FROM ann_consumer_watermark WHERE embedding_model = 'alpha'",
            0,
        ),
        (
            "SELECT COUNT(*) FROM ann_consumer_pending WHERE embedding_model = 'alpha'",
            0,
        ),
    ] {
        assert_eq!(store.count(sql), alpha_left, "{sql}");
    }

    // The engine staying in service keeps everything.
    assert_eq!(store.status("beta"), "active");
    assert_eq!(store.count("SELECT COUNT(*) FROM vec_beta"), 3);
    assert_eq!(
        store.count("SELECT COUNT(*) FROM vector_provenance WHERE model_key = 'beta'"),
        3
    );
    assert_eq!(
        store.count("SELECT COUNT(*) FROM ann_write_log WHERE embedding_model = 'beta'"),
        3
    );
    assert_eq!(
        store.count("SELECT COUNT(*) FROM ann_consumer_watermark WHERE embedding_model = 'beta'"),
        1
    );

    assert!(report.freed_pages > 0, "{report:?}");
    assert_eq!(
        report.after.freelist_count,
        report.before.freelist_count + report.freed_pages
    );
    assert_eq!(
        report.freed_bytes,
        report.freed_pages * report.after.page_size
    );

    let engines = engine_retire::registered_engines(&store.path).expect("engines");
    let retired: Vec<(&str, bool)> = engines
        .iter()
        .map(|engine| (engine.engine_name.as_str(), engine.retired()))
        .collect();
    assert_eq!(retired, vec![("alpha", true), ("beta", false)]);
}

#[test]
fn a_model_name_an_engine_in_service_carries_keeps_its_rows() {
    let store = Store::new();
    store.register("alpha", "shared", "active");
    store.register("beta", "shared", "active");
    store.vectors("alpha", "alpha", 2);
    store.vectors("beta", "shared", 5);

    let report = apply(&store, &["alpha"]).expect("apply");
    let alpha = &report.engines[0];
    assert_eq!(alpha.model_names, names(&["alpha"]));
    assert_eq!(alpha.shared_model_names, names(&["shared"]));
    assert_eq!((alpha.write_log_rows, alpha.consumer_rows), (2, 2));
    assert_eq!(
        store.count("SELECT COUNT(*) FROM ann_write_log WHERE embedding_model = 'shared'"),
        5
    );
    assert_eq!(
        store.count("SELECT COUNT(*) FROM ann_consumer_watermark WHERE embedding_model = 'shared'"),
        1
    );
    assert_eq!(store.count("SELECT COUNT(*) FROM vec_beta"), 5);
}

#[test]
fn refused_requests_write_nothing() {
    let store = Store::new();
    store.register("alpha", "alpha-model", "active");
    store.register("gamma", "gamma-model", "archived");
    store.register("a-b", "ab-model", "active");
    store.register("a_b", "ab-model-2", "active");
    store.vectors("alpha", "alpha", 2);
    store.vectors("a_b", "a_b", 2);

    for (request, expected) in [
        (vec!["missing"], "no engine named \"missing\""),
        (vec!["alpha", "alpha"], "named more than once"),
        (vec!["gamma"], "already retired"),
        (vec!["a-b"], "shares the vector table vec_a_b"),
        (vec!["alpha", "missing"], "no engine named \"missing\""),
    ] {
        let error = apply(&store, &request).expect_err("refused");
        assert!(
            matches!(&error, RetireError::Invalid(message) if message.contains(expected)),
            "{request:?}: {error}"
        );
        assert!(
            engine_retire::plan(&store.path, &names(&request)).is_err(),
            "{request:?}: the plan refuses as the apply does"
        );
        assert!(store.table_exists("vec_alpha"), "{request:?}");
        assert!(store.table_exists("vec_a_b"), "{request:?}");
        assert_eq!(store.status("alpha"), "active", "{request:?}");
        assert_eq!(store.status("a-b"), "active", "{request:?}");
        assert_eq!(
            store.count("SELECT COUNT(*) FROM ann_write_log"),
            4,
            "{request:?}"
        );
    }
}

#[test]
fn two_engines_of_one_request_sharing_a_table_count_it_once() {
    let store = Store::new();
    store.register("x-y", "xy-model", "active");
    store.register("x_y", "xy-model", "active");
    store.vectors("x_y", "x_y", 4);

    let report = apply(&store, &["x-y", "x_y"]).expect("apply");
    let counted: Vec<(bool, u64, u64)> = report
        .engines
        .iter()
        .map(|engine| {
            (
                engine.vector_table_exists,
                engine.vectors,
                engine.provenance_rows,
            )
        })
        .collect();
    assert_eq!(counted, vec![(true, 4, 4), (false, 0, 0)]);
    assert_eq!(report.engines[0].model_names, names(&["x-y", "xy-model"]));
    assert_eq!(report.engines[1].model_names, names(&["x_y"]));
    assert!(!store.table_exists("vec_x_y"));
    assert_eq!(store.status("x-y"), "archived");
    assert_eq!(store.status("x_y"), "archived");
    assert_eq!(store.count("SELECT COUNT(*) FROM ann_write_log"), 0);
}

#[test]
fn a_store_without_a_registry_has_no_engines_and_a_missing_file_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let empty = dir.path().join("empty.db");
    Connection::open(&empty)
        .unwrap()
        .execute_batch("CREATE TABLE unrelated (id INTEGER)")
        .unwrap();
    assert!(engine_retire::registered_engines(&empty)
        .unwrap()
        .is_empty());
    assert!(matches!(
        engine_retire::plan(&empty, &names(&["alpha"])),
        Err(RetireError::Invalid(_))
    ));

    let missing = dir.path().join("missing.db");
    assert!(matches!(
        engine_retire::apply(&missing, &names(&["alpha"]), Duration::from_secs(1)),
        Err(RetireError::Invalid(message)) if message.contains("does not exist")
    ));
    assert!(!missing.exists(), "a refused apply creates no file");
}

#[test]
fn the_table_key_matches_the_runtime_mapping() {
    assert_eq!(
        engine_retire::vector_table_key("bge-small-en-v1.5"),
        "bge_small_en_v1_5"
    );
    assert_eq!(engine_retire::vector_table_key("a\u{e9}b"), "a_b");
}
