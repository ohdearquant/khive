//! The record kind check of an operation store takes `goal` through the pack's declared table
//! rebuild (ADR-028 Amendment A7), on a store a 0.25.0 boot created and keeps open beside it.
//!
//! The released boot applies 0.25.0's operation statements: `sql/` is unchanged since 0.25.0 but
//! for the kind check, whose released text is `fixtures/operation-records-0.25.0.sql`, and the
//! operations table's nullable `recorded_at_us`. This tree's open writes that column, so the released
//! boot here takes it from `sql/`; a released binary names the columns it inserts and leaves it
//! null, and the last test adds it to a store created without it. Both boots
//! record through this tree's verbs, whose record SQL is unchanged since 0.25.0 as well, so this
//! shows the storage side of a released binary. A released binary's payload enum has no goal
//! kind, so it decodes a goal record as this tree decodes a `typing` record, a kind it does not
//! know yet: the operation holding one is refused by name and every other one is read.

use std::path::{Path, PathBuf};

use khive_pack_operation::OperationPack;
use khive_runtime::{
    KhiveRuntime, PackRegistry, RequestIdentity, RuntimeConfig, VerbRegistry, VerbRegistryBuilder,
};
use khive_storage::{SqlStatement, SqlValue};
use khive_types::Pack;
use serde_json::{json, Value};

use khive_pack_forms as _;
use khive_pack_kg as _;

const TYPES: &str = "filing-types";
const CLERK: &str = "clerk-x";
const AS_OF: &str = "2100-01-01T00:00:00.000000Z";

/// The operation pack's schema statements as 0.25.0 applies them at its start.
const RELEASED_STATEMENTS: &[&str] = &[
    include_str!("../sql/001-operation-definitions.sql"),
    include_str!("../sql/002-operations.sql"),
    include_str!("fixtures/operation-records-0.25.0.sql"),
    include_str!("../sql/004-operation-slot-decisions.sql"),
    include_str!("../sql/005-operation-source-orders.sql"),
    include_str!("../sql/006-operation-record-actors.sql"),
];

/// The operation pack's schema statements before the operation row kept the store's time.
const UNSTAMPED_STATEMENTS: &[&str] = &[
    include_str!("../sql/001-operation-definitions.sql"),
    include_str!("fixtures/operations-0.25.0.sql"),
    include_str!("../sql/003-operation-records.sql"),
    include_str!("../sql/004-operation-slot-decisions.sql"),
    include_str!("../sql/005-operation-source-orders.sql"),
    include_str!("../sql/006-operation-record-actors.sql"),
    include_str!("../sql/007-operation-namespace-lists.sql"),
];

#[derive(Clone, Copy)]
enum Boot {
    /// The schema a 0.25.0 binary applies at its start.
    Released,
    /// The schema before the operation row kept the store's time, with no column additions.
    Unstamped,
    /// This tree's schema plan, with its declared rebuild.
    Current,
}

struct Store {
    registry: VerbRegistry,
    runtime: KhiveRuntime,
}

fn clerk() -> RequestIdentity {
    RequestIdentity {
        namespace: "local".to_owned(),
        actor_id: Some(CLERK.to_owned()),
        visible_namespaces: vec![TYPES.to_owned()],
        ..Default::default()
    }
}

fn author() -> RequestIdentity {
    RequestIdentity {
        namespace: TYPES.to_owned(),
        actor_id: Some("type-author".to_owned()),
        ..Default::default()
    }
}

fn person(key: &str) -> Value {
    json!({"kind": "person", "key": key})
}

impl Store {
    fn open(path: &Path, boot: Boot) -> Self {
        let packs = vec![
            "kg".to_owned(),
            "forms".to_owned(),
            OperationPack::NAME.to_owned(),
        ];
        let runtime = KhiveRuntime::new(RuntimeConfig {
            db_path: Some(path.to_path_buf()),
            packs: packs.clone(),
            actor_id: Some(CLERK.to_owned()),
            ..RuntimeConfig::no_embeddings()
        })
        .expect("file runtime without embedding services");
        let mut builder = VerbRegistryBuilder::new();
        builder.with_actor_id(Some(CLERK.to_owned()));
        PackRegistry::register_packs(&packs, runtime.clone(), &mut builder)
            .expect("the operation pack and the packs it requires");
        let registry = builder.build().expect("registry");
        match boot {
            Boot::Current => registry
                .apply_schema_plans_with_map(&Default::default(), runtime.backend())
                .expect("current schema"),
            Boot::Released | Boot::Unstamped => {
                for (plan, additions) in registry.all_schema_plans_with_columns() {
                    if plan.pack != OperationPack::NAME {
                        runtime
                            .backend()
                            .apply_pack_ddl_statements_with_columns(plan.statements, additions)
                            .expect("schema of the required packs");
                    }
                }
                runtime
                    .backend()
                    .apply_pack_ddl_statements(if matches!(boot, Boot::Released) {
                        RELEASED_STATEMENTS
                    } else {
                        UNSTAMPED_STATEMENTS
                    })
                    .expect("released operation schema");
            }
        }
        runtime.install_edge_rules(registry.all_edge_rules());
        Self { registry, runtime }
    }

    async fn call(&self, identity: RequestIdentity, verb: &str, params: Value) -> Value {
        self.registry
            .dispatch_with_identity(verb, params.clone(), Some(identity))
            .await
            .unwrap_or_else(|e| panic!("{verb} {params}: {e}"))
    }

    async fn define(&self) {
        let document: Value =
            serde_json::from_str(include_str!("fixtures/joint-filing.json")).expect("fixture");
        self.call(
            author(),
            "operation.define",
            json!({"document": document, "namespace": TYPES}),
        )
        .await;
    }

    /// An operation with two applicants, the office and the preparer: four binding records.
    async fn opened(&self) -> String {
        let opened = self
            .call(
                clerk(),
                "operation.open",
                json!({
                    "type": "joint-filing",
                    "bindings": {
                        "applicant": [person("a1"), person("a2")],
                        "office": {"kind": "office", "key": "registry"},
                        "preparer": person("preparer-1"),
                    }
                }),
            )
            .await;
        opened["operation_id"]
            .as_str()
            .expect("operation id")
            .to_owned()
    }

    async fn record(&self, operation: &str, key: &str) {
        self.call(
            clerk(),
            "operation.record",
            json!({
                "operation": operation,
                "items": [{"kind": "act", "key": key, "step": "request"}],
            }),
        )
        .await;
    }

    async fn frontier(&self, operation: &str) -> Value {
        self.call(
            clerk(),
            "operation.frontier",
            json!({"operation": operation, "as_of": AS_OF}),
        )
        .await
    }

    async fn frontier_error(&self, operation: &str) -> String {
        self.registry
            .dispatch_with_identity(
                "operation.frontier",
                json!({"operation": operation, "as_of": AS_OF}),
                Some(clerk()),
            )
            .await
            .expect_err("a frontier over a record kind the reader does not know")
            .to_string()
    }

    /// The `value` column of every row the query returns.
    async fn values(&self, sql: &str) -> Vec<String> {
        let mut reader = self.runtime.sql().reader().await.expect("sql reader");
        reader
            .query_all(SqlStatement::new(sql, vec![]))
            .await
            .unwrap_or_else(|e| panic!("{sql}: {e}"))
            .iter()
            .map(|row| row.text("value").expect("value").to_owned())
            .collect()
    }

    /// Every row of both tables, one line each, in key order.
    async fn rows(&self) -> Vec<String> {
        let mut rows = self
            .values(
                "SELECT operation_id || '|' || sequence || '|' || namespace || '|' || kind \
                 || '|' || caller_key || '|' || payload_digest || '|' || hex(payload_bytes) \
                 || '|' || observed_at_us || '|' || recorded_at_us \
                 || '|' || COALESCE(supersedes_sequence, '') AS value \
                 FROM operation_records ORDER BY operation_id, sequence",
            )
            .await;
        rows.extend(
            self.values(
                "SELECT operation_id || '|' || sequence || '|' || namespace || '|' || recorded_by \
                 AS value FROM operation_record_actors ORDER BY operation_id, sequence",
            )
            .await,
        );
        rows
    }

    /// The declared type of `operations.recorded_at_us`, none while the table lacks it.
    async fn recorded_column(&self) -> Vec<String> {
        self.values(
            "SELECT type AS value FROM pragma_table_info('operations') \
             WHERE name = 'recorded_at_us'",
        )
        .await
    }

    async fn stored_records_table(&self) -> String {
        self.values(
            "SELECT sql AS value FROM sqlite_schema \
             WHERE type = 'table' AND name = 'operation_records'",
        )
        .await
        .concat()
    }

    /// Where each table's pages start: a rebuilt table starts somewhere else.
    async fn root_pages(&self) -> Vec<String> {
        self.values(
            "SELECT name || ' ' || rootpage AS value FROM sqlite_schema WHERE type = 'table' \
             AND name IN ('operation_records', 'operation_record_actors') ORDER BY name",
        )
        .await
    }

    /// The triggers and indexes on both tables.
    async fn guards(&self) -> Vec<String> {
        self.values(
            "SELECT type || ' ' || name AS value FROM sqlite_schema \
             WHERE type IN ('trigger', 'index') \
             AND tbl_name IN ('operation_records', 'operation_record_actors') \
             AND name NOT LIKE 'sqlite_%' ORDER BY name",
        )
        .await
    }

    async fn execute(&self, sql: &str, operation: &str) -> Result<u64, String> {
        let mut writer = self.runtime.sql().writer().await.expect("sql writer");
        writer
            .execute(SqlStatement::new(
                sql,
                vec![SqlValue::Text(operation.to_owned())],
            ))
            .await
            .map_err(|e| e.to_string())
    }

    /// A record of `kind` at the operation's next sequence, written directly with the payload
    /// whose bytes are `payload` in hex.
    async fn insert_kind(&self, operation: &str, kind: &str, payload: &str) -> Result<u64, String> {
        self.execute(
            &format!(
                "INSERT INTO operation_records (operation_id, sequence, namespace, kind, caller_key, \
                 payload_digest, payload_bytes, observed_at_us, recorded_at_us) \
                 SELECT operation_id, MAX(sequence) + 1, namespace, '{kind}', '{kind}-1', \
                 '{kind}-digest', x'{payload}', 0, 0 FROM operation_records \
                 WHERE operation_id = ?1 GROUP BY operation_id, namespace"
            ),
            operation,
        )
        .await
    }

    /// A `goal` row whose payload is `{"goal":"permit","kind":"goal"}`.
    async fn insert_goal(&self, operation: &str) -> Result<u64, String> {
        self.insert_kind(
            operation,
            "goal",
            "7b22676f616c223a227065726d6974222c226b696e64223a22676f616c227d",
        )
        .await
    }

    async fn assert_append_only(&self, operation: &str) {
        for (sql, refusal) in [
            (
                "UPDATE operation_records SET caller_key = 'changed' WHERE operation_id = ?1",
                "operation records are immutable",
            ),
            (
                "DELETE FROM operation_records WHERE operation_id = ?1",
                "operation records are immutable",
            ),
            (
                "UPDATE operation_record_actors SET recorded_by = 'changed' WHERE operation_id = ?1",
                "operation record actors are immutable",
            ),
            (
                "DELETE FROM operation_record_actors WHERE operation_id = ?1",
                "operation record actors are immutable",
            ),
        ] {
            let error = self.execute(sql, operation).await.expect_err(sql);
            assert!(error.contains(refusal), "{sql}: {error}");
        }
    }
}

fn scratch_store() -> PathBuf {
    std::env::temp_dir().join(format!("operation-rebuild-{}.db", uuid::Uuid::new_v4()))
}

#[tokio::test]
async fn a_released_store_is_rebuilt_once_while_the_released_boot_keeps_reading_and_appending() {
    let path = scratch_store();
    let released = Store::open(&path, Boot::Released);
    released.define().await;
    let first = released.opened().await;
    released.record(&first, "request-1").await;
    assert!(!released.stored_records_table().await.contains("'goal'"));
    let refused = released
        .insert_goal(&first)
        .await
        .expect_err("the released check refuses goal");
    assert!(
        refused.to_lowercase().contains("check constraint"),
        "{refused}"
    );
    let rows = released.rows().await;
    let guards = released.guards().await;
    assert_eq!(guards.len(), 10, "{guards:?}");
    let pages = released.root_pages().await;
    let first_frontier = released.frontier(&first).await;

    // The current boot rebuilds both tables while the released boot stays open.
    let current = Store::open(&path, Boot::Current);
    assert!(current.stored_records_table().await.contains("'goal'"));
    assert_ne!(current.root_pages().await, pages);
    assert_eq!(current.rows().await, rows);
    assert_eq!(current.guards().await, guards);
    assert_eq!(
        current
            .values("SELECT CAST(count(*) AS TEXT) AS value FROM pragma_foreign_key_check")
            .await,
        ["0"]
    );
    current.assert_append_only(&first).await;

    // Each boot reads what the other wrote, the released one through its open connections.
    assert_eq!(released.frontier(&first).await, first_frontier);
    assert_eq!(current.frontier(&first).await, first_frontier);
    let second = released.opened().await;
    released.record(&second, "request-2").await;
    assert_eq!(
        current.frontier(&second).await,
        released.frontier(&second).await
    );
    let third = current.opened().await;
    current.record(&third, "request-3").await;
    assert_eq!(
        released.frontier(&third).await,
        current.frontier(&third).await
    );

    // The rebuilt check admits the new kind, and this tree reads past a goal: the operation
    // owes what it owed before, with one more record applied.
    let mut owed = current.frontier(&third).await;
    let applied = owed["records_applied"].take();
    current
        .insert_goal(&third)
        .await
        .expect("the rebuilt check admits goal");
    // A kind the reader does not know, as a goal is to 0.25.0: that operation is refused by
    // name and no other.
    let fifth = current.opened().await;
    current
        .insert_kind(&fifth, "typing", "7b226b696e64223a22747970696e67227d")
        .await
        .expect("the check admits typing");
    for store in [&released, &current] {
        let mut read = store.frontier(&third).await;
        assert_eq!(
            read["records_applied"].take(),
            json!(applied.as_u64().expect("a count") + 1)
        );
        assert_eq!(read, owed);
        let error = store.frontier_error(&fifth).await;
        assert!(
            error.contains(&format!("operation {fifth}: record payload"))
                && error.contains("typing"),
            "{error}"
        );
        assert_eq!(store.frontier(&first).await, first_frontier);
    }

    let rows = current.rows().await;
    let pages = current.root_pages().await;
    drop(released);
    drop(current);

    // Each starts again: the released statements change nothing and nothing is rebuilt twice.
    let released = Store::open(&path, Boot::Released);
    assert_eq!(released.root_pages().await, pages);
    assert_eq!(released.rows().await, rows);
    let fourth = released.opened().await;
    released.record(&fourth, "request-4").await;
    let current = Store::open(&path, Boot::Current);
    assert_eq!(current.root_pages().await, pages);
    assert_eq!(
        current.frontier(&fourth).await,
        released.frontier(&fourth).await
    );
    drop(released);
    drop(current);
    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
    }
}

/// An operation an earlier build opened keeps its time and reads no recorded time. The column is
/// added once at the next start, and an operation opened after it carries the store's time.
#[tokio::test]
async fn an_operation_an_earlier_build_opened_reads_no_recorded_time() {
    let path = scratch_store();
    let earlier = Store::open(&path, Boot::Unstamped);
    earlier.define().await;
    assert!(earlier.recorded_column().await.is_empty());
    // The row as that build wrote it, at 2030-01-02T03:04:05Z: its opened_at_us is the time it
    // was written.
    let old = uuid::Uuid::now_v7().to_string();
    earlier
        .execute(
            "INSERT INTO operations (operation_id, namespace, definition_namespace, \
             definition_id, definition_version, definition_digest, opened_by, opened_at_us) \
             SELECT ?1, 'local', namespace, definition_id, version, digest, 'clerk-x', \
             1893553445000000 FROM operation_definitions \
             WHERE kind = 'operation_type' AND definition_id = 'joint-filing'",
            &old,
        )
        .await
        .expect("an operation as an earlier build writes it");
    drop(earlier);

    // Two starts: the first adds the column, the second finds it.
    for _ in 0..2 {
        let current = Store::open(&path, Boot::Current);
        assert_eq!(current.recorded_column().await, ["INTEGER"]);
        let read = current.frontier(&old).await;
        assert_eq!(read["opened_at"], "2030-01-02T03:04:05.000000Z", "{read}");
        assert_eq!(read["recorded_at"], Value::Null, "{read}");
        // Opened with no stated time, an operation is opened when the store writes it.
        let new = current.opened().await;
        let read = current.frontier(&new).await;
        assert!(read["recorded_at"].is_string(), "{read}");
        assert_eq!(read["recorded_at"], read["opened_at"], "{read}");
        assert_eq!(
            current
                .values("SELECT typeof(recorded_at_us) AS value FROM operations ORDER BY rowid")
                .await[0],
            "null"
        );
    }
    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
    }
}

/// The text of one `CREATE TABLE` body, from after `opening` to the closing line.
fn create_body(sql: &str, opening: &str) -> String {
    let start = sql
        .find(opening)
        .unwrap_or_else(|| panic!("no {opening:?}"))
        + opening.len();
    let end = start + sql[start..].find("\n);").expect("end of the CREATE TABLE");
    sql[start..end].to_owned()
}

/// The rebuild creates each table exactly as the pack's own statement does, under another name.
#[test]
fn the_rebuild_creates_each_table_as_its_own_statement_does() {
    let script = include_str!("../sql/replace-operation-records.sql");
    for (statement, table) in [
        (
            include_str!("../sql/003-operation-records.sql"),
            "operation_records",
        ),
        (
            include_str!("../sql/006-operation-record-actors.sql"),
            "operation_record_actors",
        ),
    ] {
        let declared = create_body(statement, &format!("CREATE TABLE IF NOT EXISTS {table} ("));
        let rebuilt = create_body(script, &format!("CREATE TABLE {table}_replacement ("))
            .replace("operation_records_replacement", "operation_records");
        assert_eq!(rebuilt, declared, "{table}");
    }
}
