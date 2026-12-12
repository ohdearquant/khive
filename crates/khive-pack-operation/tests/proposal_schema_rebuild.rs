//! `operation_proposals` takes later versions through the pack's declared table rebuild (ADR-028
//! Amendment A7, ADR-222 A37.3), on a store whose table was created when it held version 1
//! proposals only: the table gains `base_version` and `base_digest`, keeps every row field for
//! field, and then admits exactly the two row shapes. The rebuild runs in the transaction that
//! applies the pack's schema, so a failed one leaves the table as it was.

use std::path::{Path, PathBuf};

use khive_pack_operation::OperationPack;
use khive_runtime::{KhiveRuntime, PackRegistry, RuntimeConfig, VerbRegistryBuilder};
use khive_storage::SqlStatement;
use khive_types::Pack;

use khive_pack_forms as _;
use khive_pack_kg as _;

/// The operation pack's statements before a proposal could name a base version.
const EARLIER_STATEMENTS: &[&str] = &[
    include_str!("../sql/001-operation-definitions.sql"),
    include_str!("../sql/002-operations.sql"),
    include_str!("../sql/003-operation-records.sql"),
    include_str!("../sql/004-operation-slot-decisions.sql"),
    include_str!("../sql/005-operation-source-orders.sql"),
    include_str!("../sql/006-operation-record-actors.sql"),
    include_str!("../sql/007-operation-namespace-lists.sql"),
    include_str!("fixtures/operation-proposals-version-1.sql"),
    include_str!("../sql/009-operation-approvals.sql"),
    include_str!("../sql/010-operation-approver-lists.sql"),
    include_str!("../sql/011-operation-scoreboards.sql"),
];

/// Text only the rebuilt table's stored statement holds.
const MARKER: &str = "version = base_version + 1";

/// Every column a version 1 row has held since the table was created, one line per row.
const VERSION_1_ROWS: &str = "SELECT proposal_id || '|' || namespace || '|' || type_id || '|' \
     || version || '|' || goal || '|' || trace || '|' || voided || '|' || candidate_digest || '|' \
     || set_digest || '|' || created_at_us AS value FROM operation_proposals ORDER BY proposal_id";

struct Store {
    runtime: KhiveRuntime,
}

/// How far `open` takes the operation schema.
#[derive(Clone, Copy, PartialEq)]
enum Schema {
    /// As it was before later versions.
    Earlier,
    /// The earlier schema with the pack's column additions applied and nothing rebuilt: the
    /// state the rebuild's marker check reads, inside the transaction that applies the schema.
    ColumnsAdded,
    /// As this tree applies it.
    Current,
}

/// The store at `path`, its operation schema as `schema` names.
fn open(path: &Path, schema: Schema) -> Result<Store, String> {
    let packs = vec![
        "kg".to_owned(),
        "forms".to_owned(),
        OperationPack::NAME.to_owned(),
    ];
    let runtime = KhiveRuntime::new(RuntimeConfig {
        db_path: Some(path.to_path_buf()),
        packs: packs.clone(),
        ..RuntimeConfig::no_embeddings()
    })
    .expect("file runtime without embedding services");
    let mut builder = VerbRegistryBuilder::new();
    PackRegistry::register_packs(&packs, runtime.clone(), &mut builder)
        .expect("the operation pack and the packs it requires");
    let registry = builder.build().expect("registry");
    if schema == Schema::Current {
        registry
            .apply_schema_plans_with_map(&Default::default(), runtime.backend())
            .map_err(|error| format!("{error:?}"))?;
        return Ok(Store { runtime });
    }
    let mut operation_additions = None;
    for (plan, additions) in registry.all_schema_plans_with_columns() {
        if plan.pack == OperationPack::NAME {
            operation_additions = Some(additions);
        } else {
            runtime
                .backend()
                .apply_pack_ddl_statements_with_columns(plan.statements, additions)
                .expect("schema of the required packs");
        }
    }
    runtime
        .backend()
        .apply_pack_ddl_statements(EARLIER_STATEMENTS)
        .expect("the earlier operation schema");
    if schema == Schema::ColumnsAdded {
        runtime
            .backend()
            .apply_pack_ddl_statements_with_columns(
                &[],
                operation_additions.expect("the operation pack's plan"),
            )
            .expect("the operation pack's column additions");
    }
    Ok(Store { runtime })
}

impl Store {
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

    async fn execute(&self, sql: &str) -> Result<u64, String> {
        let mut writer = self.runtime.sql().writer().await.expect("sql writer");
        writer
            .execute(SqlStatement::new(sql, vec![]))
            .await
            .map_err(|e| e.to_string())
    }

    async fn stored_table(&self) -> String {
        self.values(
            "SELECT sql AS value FROM sqlite_schema \
             WHERE type = 'table' AND name = 'operation_proposals'",
        )
        .await
        .concat()
    }

    async fn columns(&self) -> Vec<String> {
        self.values(
            "SELECT name || ' ' || type AS value FROM pragma_table_info('operation_proposals') \
             ORDER BY cid",
        )
        .await
    }

    async fn root_page(&self) -> Vec<String> {
        self.values(
            "SELECT CAST(rootpage AS TEXT) AS value FROM sqlite_schema \
             WHERE type = 'table' AND name = 'operation_proposals'",
        )
        .await
    }

    /// The triggers and indexes on the table, sorted.
    async fn guards(&self) -> Vec<String> {
        let mut guards = self
            .values(
                "SELECT type || ' ' || name AS value FROM sqlite_schema \
                 WHERE type IN ('trigger', 'index') AND tbl_name = 'operation_proposals' \
                 AND name NOT LIKE 'sqlite_%'",
            )
            .await;
        guards.sort();
        guards
    }
}

fn version_1_row(id: &str, version: i64) -> String {
    format!(
        "INSERT INTO operation_proposals (proposal_id, namespace, type_id, version, goal, trace, \
         voided, candidate_digest, set_digest, created_at_us) VALUES ('{id}', 'types', \
         'sign-off', {version}, 'permit', 'trace-{id}', 'keep', 'candidate-{id}', 'set-{id}', 1000)"
    )
}

fn scratch_store() -> PathBuf {
    std::env::temp_dir().join(format!("operation-proposals-{}.db", uuid::Uuid::new_v4()))
}

fn remove(path: &Path) {
    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
    }
}

fn assert_refused_by_check(result: Result<u64, String>, case: &str) {
    let error = result.expect_err(case);
    assert!(
        error.to_lowercase().contains("check constraint"),
        "{case}: {error}"
    );
}

#[tokio::test]
async fn a_table_of_version_1_proposals_keeps_every_row_and_takes_the_two_row_shapes() {
    let path = scratch_store();
    let earlier = open(&path, Schema::Earlier).expect("earlier schema");
    for id in ["p-1", "p-2"] {
        earlier
            .execute(&version_1_row(id, 1))
            .await
            .expect("a version 1 row as the earlier table holds it");
    }
    assert!(!earlier.stored_table().await.contains(MARKER));
    assert_eq!(earlier.columns().await.len(), 10);
    let rows = earlier.values(VERSION_1_ROWS).await;
    assert_eq!(rows.len(), 2);
    let mut guards = earlier.guards().await;
    assert_eq!(guards.len(), 4, "{guards:?}");
    let page = earlier.root_page().await;
    drop(earlier);

    let current = open(&path, Schema::Current).expect("current schema");
    assert!(current.stored_table().await.contains(MARKER));
    assert_ne!(current.root_page().await, page);
    assert_eq!(
        current.columns().await[10..],
        ["base_version INTEGER", "base_digest TEXT"]
    );
    assert_eq!(current.values(VERSION_1_ROWS).await, rows);
    assert_eq!(
        current
            .values(
                "SELECT typeof(base_version) || ' ' || typeof(base_digest) AS value \
                 FROM operation_proposals ORDER BY proposal_id"
            )
            .await,
        ["null null", "null null"]
    );
    guards.push("index operation_proposals_later".to_owned());
    guards.sort();
    assert_eq!(current.guards().await, guards);

    // A later version: a base version and its digest, and no goal, trace or mode.
    let later = "INSERT INTO operation_proposals (proposal_id, namespace, type_id, version, \
        candidate_digest, set_digest, created_at_us, base_version, base_digest) VALUES \
        ('later-1', 'types', 'sign-off', 2, 'candidate-later', 'evidence-later', 2000, 1, \
        'digest-v1')";
    current.execute(later).await.expect("a later version");
    for (case, sql) in [
        (
            "a later version with a goal, trace and mode",
            "INSERT INTO operation_proposals (proposal_id, namespace, type_id, version, goal, \
             trace, voided, candidate_digest, set_digest, created_at_us, base_version, \
             base_digest) VALUES ('later-2', 'types', 'sign-off', 2, 'permit', 'trace', 'keep', \
             'candidate', 'evidence', 2000, 1, 'digest-v1')",
        ),
        (
            "a later version two past its base",
            "INSERT INTO operation_proposals (proposal_id, namespace, type_id, version, \
             candidate_digest, set_digest, created_at_us, base_version, base_digest) VALUES \
             ('later-3', 'types', 'sign-off', 3, 'candidate', 'evidence', 2000, 1, 'digest-v1')",
        ),
        (
            "a later version with no base digest",
            "INSERT INTO operation_proposals (proposal_id, namespace, type_id, version, \
             candidate_digest, set_digest, created_at_us, base_version) VALUES \
             ('later-4', 'types', 'sign-off', 2, 'candidate', 'evidence', 2000, 1)",
        ),
        (
            "a version 1 naming a base",
            "INSERT INTO operation_proposals (proposal_id, namespace, type_id, version, goal, \
             trace, voided, candidate_digest, set_digest, created_at_us, base_version, \
             base_digest) VALUES ('p-3', 'types', 'sign-off', 1, 'permit', 'trace', 'keep', \
             'candidate', 'set', 2000, 1, 'digest-v1')",
        ),
        (
            "a version 1 with no trace",
            "INSERT INTO operation_proposals (proposal_id, namespace, type_id, version, goal, \
             voided, candidate_digest, set_digest, created_at_us) VALUES ('p-4', 'types', \
             'sign-off', 1, 'permit', 'keep', 'candidate', 'set', 2000)",
        ),
        ("a version 2 with no base", &version_1_row("p-5", 2)),
    ] {
        assert_refused_by_check(current.execute(sql).await, case);
    }
    for sql in [
        "UPDATE operation_proposals SET set_digest = 'changed' WHERE proposal_id = 'p-1'",
        "DELETE FROM operation_proposals WHERE proposal_id = 'p-1'",
        &version_1_row("p-1", 1),
    ] {
        let error = current.execute(sql).await.expect_err(sql);
        assert!(
            error.contains("operation proposals are immutable"),
            "{sql}: {error}"
        );
    }
    let page = current.root_page().await;
    let all = current
        .values("SELECT proposal_id AS value FROM operation_proposals ORDER BY proposal_id")
        .await;
    drop(current);

    // A second start finds the marker and rebuilds nothing.
    let again = open(&path, Schema::Current).expect("current schema again");
    assert_eq!(again.root_page().await, page);
    assert_eq!(
        again
            .values("SELECT proposal_id AS value FROM operation_proposals ORDER BY proposal_id")
            .await,
        all
    );
    drop(again);
    remove(&path);
}

/// A row the new shapes refuse stops the rebuild, and the transaction that applies the pack's
/// schema takes the column additions back with it: the table is as the earlier schema left it.
#[tokio::test]
async fn a_row_the_new_shapes_refuse_leaves_the_table_as_it_was() {
    let path = scratch_store();
    let earlier = open(&path, Schema::Earlier).expect("earlier schema");
    earlier
        .execute(&version_1_row("p-1", 1))
        .await
        .expect("a version 1 row");
    // The earlier check took any version; the new shapes take a goal on a version 1 alone.
    earlier
        .execute(&version_1_row("p-2", 2))
        .await
        .expect("a version 2 row the earlier check admits");
    let rows = earlier.values(VERSION_1_ROWS).await;
    let columns = earlier.columns().await;
    let stored = earlier.stored_table().await;
    let page = earlier.root_page().await;
    drop(earlier);

    let error = match open(&path, Schema::Current) {
        Ok(_) => panic!("the rebuild must refuse a row of neither shape"),
        Err(error) => error,
    };
    assert!(error.contains("operation_proposals"), "{error}");

    let earlier = open(&path, Schema::Earlier).expect("earlier schema after the refusal");
    assert_eq!(earlier.stored_table().await, stored);
    assert_eq!(earlier.columns().await, columns);
    assert_eq!(earlier.root_page().await, page);
    assert_eq!(earlier.values(VERSION_1_ROWS).await, rows);
    drop(earlier);
    remove(&path);
}

/// The marker separates the two states the rebuild's check reads. Once the column additions
/// have run, the stored statement names both new columns and still lacks the marker, so a
/// column name could not tell the two apart; once the table is rebuilt, the statement holds it.
#[tokio::test]
async fn the_marker_is_absent_after_the_column_additions_and_present_after_the_rebuild() {
    let path = scratch_store();
    let added = open(&path, Schema::ColumnsAdded).expect("earlier schema and the added columns");
    let stored = added.stored_table().await;
    assert!(
        stored.contains("base_version") && stored.contains("base_digest"),
        "{stored}"
    );
    assert!(!stored.contains(MARKER), "{stored}");
    assert_eq!(
        added.columns().await[10..],
        ["base_version INTEGER", "base_digest TEXT"]
    );
    let page = added.root_page().await;
    drop(added);

    let current = open(&path, Schema::Current).expect("current schema");
    assert!(current.stored_table().await.contains(MARKER));
    assert_ne!(current.root_page().await, page, "the table is rebuilt");
    drop(current);
    remove(&path);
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

/// The rebuild creates the table exactly as the pack's own statement does, under another name,
/// and both carry the marker.
#[test]
fn the_rebuild_creates_the_table_as_its_own_statement_does() {
    let statement = include_str!("../sql/008-operation-proposals.sql");
    let script = include_str!("../sql/replace-operation-proposals.sql");
    let declared = create_body(
        statement,
        "CREATE TABLE IF NOT EXISTS operation_proposals (",
    );
    let rebuilt = create_body(script, "CREATE TABLE operation_proposals_replacement (");
    assert_eq!(rebuilt, declared);
    assert!(declared.contains(MARKER));
    assert!(!include_str!("fixtures/operation-proposals-version-1.sql").contains(MARKER));
}
