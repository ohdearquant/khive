//! Declared table rebuilds (ADR-028 Amendment A7) over a parent table with a widened check and
//! a child that references it, both append-only.

use khive_types::PackTableReplacement;
use rusqlite::types::Value;

use super::replace::table_rows;
use crate::StorageBackend;

macro_rules! items_table {
    ($kinds:literal) => {
        concat!(
            "CREATE TABLE IF NOT EXISTS items (id INTEGER PRIMARY KEY, \
             kind TEXT NOT NULL CHECK (kind IN (",
            $kinds,
            ")), body BLOB)"
        )
    };
}

const ITEMS_KIND: &str = "CREATE INDEX IF NOT EXISTS items_kind ON items(kind)";
const ITEMS_NO_UPDATE: &str = "CREATE TRIGGER IF NOT EXISTS items_no_update \
     BEFORE UPDATE ON items BEGIN SELECT RAISE(ABORT, 'items are immutable'); END";
const ITEMS_NO_DELETE: &str = "CREATE TRIGGER IF NOT EXISTS items_no_delete \
     BEFORE DELETE ON items BEGIN SELECT RAISE(ABORT, 'items are immutable'); END";
const NOTES: &str = "CREATE TABLE IF NOT EXISTS item_notes (\
     item_id INTEGER NOT NULL PRIMARY KEY REFERENCES items (id), note TEXT NOT NULL)";
const NOTES_NO_UPDATE: &str = "CREATE TRIGGER IF NOT EXISTS item_notes_no_update \
     BEFORE UPDATE ON item_notes BEGIN SELECT RAISE(ABORT, 'item notes are immutable'); END";
const NOTES_NO_DELETE: &str = "CREATE TRIGGER IF NOT EXISTS item_notes_no_delete \
     BEFORE DELETE ON item_notes BEGIN SELECT RAISE(ABORT, 'item notes are immutable'); END";
/// One row per script run, so a test can tell a rebuild that ran from one that did not.
const RUNS: &str = "CREATE TABLE IF NOT EXISTS replacement_runs (run INTEGER PRIMARY KEY)";

const OLD_PLAN: &[&str] = &[
    items_table!("'a', 'b'"),
    ITEMS_KIND,
    ITEMS_NO_UPDATE,
    ITEMS_NO_DELETE,
    NOTES,
    NOTES_NO_UPDATE,
    NOTES_NO_DELETE,
    RUNS,
];
const NEW_PLAN: &[&str] = &[
    items_table!("'a', 'b', 'c'"),
    ITEMS_KIND,
    ITEMS_NO_UPDATE,
    ITEMS_NO_DELETE,
    NOTES,
    NOTES_NO_UPDATE,
    NOTES_NO_DELETE,
    RUNS,
];

macro_rules! rebuild_script {
    ($copy_filter:literal, $kinds:literal, $tail:literal) => {
        concat!(
            "CREATE TABLE items_replacement (id INTEGER PRIMARY KEY, \
             kind TEXT NOT NULL CHECK (kind IN (",
            $kinds,
            ")), body BLOB); \
             INSERT INTO items_replacement (id, kind, body) \
             SELECT id, kind, body FROM items ",
            $copy_filter,
            " ORDER BY id; \
             CREATE TABLE item_notes_replacement (item_id INTEGER NOT NULL PRIMARY KEY \
             REFERENCES items_replacement (id), note TEXT NOT NULL); \
             INSERT INTO item_notes_replacement (item_id, note) \
             SELECT item_id, note FROM item_notes ORDER BY item_id; \
             DROP TABLE item_notes; \
             DROP TABLE items; \
             ALTER TABLE items_replacement RENAME TO items; \
             ALTER TABLE item_notes_replacement RENAME TO item_notes; \
             INSERT INTO replacement_runs DEFAULT VALUES;",
            $tail
        )
    };
}

const fn replacement(script: &'static str) -> PackTableReplacement {
    PackTableReplacement {
        table: "items",
        marker: "'c'",
        columns: &["id", "kind", "body"],
        rebuilds: &["items", "item_notes"],
        script,
    }
}

const REPLACEMENT: PackTableReplacement = replacement(rebuild_script!("", "'a', 'b', 'c'", ""));
const FAILS_LAST: PackTableReplacement = replacement(rebuild_script!(
    "",
    "'a', 'b', 'c'",
    " INSERT INTO missing_table VALUES (1);"
));
const LOSES_A_ROW: PackTableReplacement =
    replacement(rebuild_script!("WHERE id <> 2", "'a', 'b', 'c'", ""));
const KEEPS_THE_OLD_CHECK: PackTableReplacement = replacement(rebuild_script!("", "'a', 'b'", ""));
const CHANGES_A_VALUE: PackTableReplacement = replacement(rebuild_script!(
    "",
    "'a', 'b', 'c'",
    " UPDATE items SET body = x'00fe' WHERE id = 1;"
));

const SEED_ROWS: &[&str] = &[
    "INSERT INTO items (id, kind, body) VALUES (1, 'a', x'00ff'), (2, 'b', NULL), (3, 'a', x'')",
    "INSERT INTO item_notes (item_id, note) VALUES (1, 'first'), (3, 'third')",
];

fn backend_with(statements: &[&'static str]) -> StorageBackend {
    let backend = StorageBackend::memory().unwrap();
    backend.apply_pack_ddl_statements(statements).unwrap();
    backend
}

fn old_store() -> StorageBackend {
    let backend = backend_with(OLD_PLAN);
    backend.apply_pack_ddl_statements(SEED_ROWS).unwrap();
    backend
}

type Rows = (Vec<Vec<Value>>, Vec<Vec<Value>>);

fn rows(backend: &StorageBackend) -> Rows {
    let reader = backend.pool().reader().unwrap();
    (
        table_rows(reader.conn(), "items").unwrap(),
        table_rows(reader.conn(), "item_notes").unwrap(),
    )
}

fn count(backend: &StorageBackend, sql: &str) -> i64 {
    backend
        .pool()
        .reader()
        .unwrap()
        .conn()
        .query_row(sql, [], |row| row.get(0))
        .unwrap()
}

fn runs(backend: &StorageBackend) -> i64 {
    count(backend, "SELECT count(*) FROM replacement_runs")
}

fn stored_items(backend: &StorageBackend) -> String {
    backend
        .pool()
        .reader()
        .unwrap()
        .conn()
        .query_row(
            "SELECT sql FROM sqlite_schema WHERE type = 'table' AND name = 'items'",
            [],
            |row| row.get(0),
        )
        .unwrap()
}

/// The tables, indexes and triggers of the two tables, by type and name.
fn schema_objects(backend: &StorageBackend) -> Vec<String> {
    let reader = backend.pool().reader().unwrap();
    let mut statement = reader
        .conn()
        .prepare(
            "SELECT type || ' ' || name FROM sqlite_schema \
             WHERE tbl_name IN ('items', 'item_notes') AND name NOT LIKE 'sqlite_%' \
             ORDER BY 1",
        )
        .unwrap();
    statement
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<Vec<String>, _>>()
        .unwrap()
}

fn write(backend: &StorageBackend, sql: &'static str) -> Result<(), String> {
    backend
        .apply_pack_ddl_statements(&[sql])
        .map_err(|error| error.to_string().to_lowercase())
}

fn assert_old_shape_kept(
    backend: &StorageBackend,
    stored: &str,
    before: &Rows,
    objects: &[String],
) {
    assert_eq!(stored_items(backend), stored);
    assert_eq!(&rows(backend), before);
    assert_eq!(schema_objects(backend), objects);
    assert_eq!(runs(backend), 0);
    let refused = write(backend, "INSERT INTO items (id, kind) VALUES (4, 'c')").unwrap_err();
    assert!(refused.contains("check constraint"), "{refused}");
}

#[test]
fn a_rebuild_widens_the_check_and_keeps_rows_triggers_indexes_and_references() {
    let backend = old_store();
    let before = rows(&backend);
    let objects = schema_objects(&backend);
    assert_eq!(
        objects,
        [
            "index items_kind",
            "table item_notes",
            "table items",
            "trigger item_notes_no_delete",
            "trigger item_notes_no_update",
            "trigger items_no_delete",
            "trigger items_no_update",
        ]
    );
    let refused = write(&backend, "INSERT INTO items (id, kind) VALUES (4, 'c')").unwrap_err();
    assert!(refused.contains("check constraint"), "{refused}");

    backend
        .apply_pack_schema(NEW_PLAN, &[], &[REPLACEMENT])
        .unwrap();

    assert_eq!(runs(&backend), 1);
    assert!(stored_items(&backend).contains("'c'"));
    assert_eq!(rows(&backend), before);
    assert_eq!(schema_objects(&backend), objects);
    assert_eq!(
        count(&backend, "SELECT count(*) FROM pragma_foreign_key_check"),
        0
    );
    write(&backend, "INSERT INTO items (id, kind) VALUES (4, 'c')").unwrap();
    for (sql, refusal) in [
        (
            "UPDATE items SET kind = 'b' WHERE id = 1",
            "items are immutable",
        ),
        ("DELETE FROM items WHERE id = 2", "items are immutable"),
        (
            "UPDATE item_notes SET note = 'changed' WHERE item_id = 1",
            "item notes are immutable",
        ),
        (
            "DELETE FROM item_notes WHERE item_id = 3",
            "item notes are immutable",
        ),
    ] {
        let error = write(&backend, sql).unwrap_err();
        assert!(error.contains(refusal), "{sql}: {error}");
    }
    // The child still references the rebuilt parent by its own name.
    let error = write(
        &backend,
        "INSERT INTO item_notes (item_id, note) VALUES (9, 'no such item')",
    )
    .unwrap_err();
    assert!(error.contains("foreign key"), "{error}");
    write(
        &backend,
        "INSERT INTO item_notes (item_id, note) VALUES (4, 'fourth')",
    )
    .unwrap();
}

#[test]
fn a_table_that_carries_the_marker_is_not_rebuilt_again() {
    let backend = old_store();
    backend
        .apply_pack_schema(NEW_PLAN, &[], &[REPLACEMENT])
        .unwrap();
    write(&backend, "INSERT INTO items (id, kind) VALUES (4, 'c')").unwrap();
    let stored = stored_items(&backend);
    let after_first = rows(&backend);

    backend
        .apply_pack_schema(NEW_PLAN, &[], &[REPLACEMENT])
        .unwrap();

    assert_eq!(runs(&backend), 1);
    assert_eq!(stored_items(&backend), stored);
    assert_eq!(rows(&backend), after_first);
}

#[test]
fn a_store_without_the_table_takes_the_new_shape_from_the_plan_alone() {
    let backend = StorageBackend::memory().unwrap();
    backend
        .apply_pack_schema(NEW_PLAN, &[], &[REPLACEMENT])
        .unwrap();

    assert_eq!(runs(&backend), 0);
    assert!(stored_items(&backend).contains("'c'"));
    write(&backend, "INSERT INTO items (id, kind) VALUES (1, 'c')").unwrap();
}

#[test]
fn a_marked_table_with_other_columns_is_refused_and_never_rebuilt() {
    let backend = backend_with(&[
        "CREATE TABLE items (id INTEGER PRIMARY KEY, \
         kind TEXT NOT NULL CHECK (kind IN ('a', 'b', 'c')))",
        NOTES,
        RUNS,
        "INSERT INTO items (id, kind) VALUES (1, 'c')",
    ]);
    let stored = stored_items(&backend);
    let before = rows(&backend);

    let error = backend
        .apply_pack_schema(NEW_PLAN, &[], &[REPLACEMENT])
        .unwrap_err()
        .to_string();

    assert!(
        error.contains("pack table replacement of items") && error.contains("carries the marker"),
        "{error}"
    );
    assert_eq!(stored_items(&backend), stored);
    assert_eq!(rows(&backend), before);
    assert_eq!(runs(&backend), 0);
    // The plan's statements ran inside the refused transaction and went back with it.
    assert_eq!(
        count(
            &backend,
            "SELECT count(*) FROM sqlite_schema WHERE type IN ('trigger', 'index') \
             AND name NOT LIKE 'sqlite_%'"
        ),
        0
    );
}

#[test]
fn a_failing_script_rolls_the_whole_plan_back() {
    let backend = old_store();
    let (stored, before, objects) = (
        stored_items(&backend),
        rows(&backend),
        schema_objects(&backend),
    );

    let error = backend
        .apply_pack_schema(NEW_PLAN, &[], &[FAILS_LAST])
        .unwrap_err()
        .to_string();

    assert!(
        error.contains("pack table replacement of items")
            && error.contains("the script failed")
            && error.contains("missing_table"),
        "{error}"
    );
    assert_old_shape_kept(&backend, &stored, &before, &objects);
}

#[test]
fn a_script_that_loses_a_row_is_refused_and_rolled_back() {
    let backend = old_store();
    let (stored, before, objects) = (
        stored_items(&backend),
        rows(&backend),
        schema_objects(&backend),
    );

    let error = backend
        .apply_pack_schema(NEW_PLAN, &[], &[LOSES_A_ROW])
        .unwrap_err()
        .to_string();

    assert!(
        error.contains("items held 3 rows before the script and 2 after"),
        "{error}"
    );
    assert_old_shape_kept(&backend, &stored, &before, &objects);
}

#[test]
fn a_script_that_changes_a_value_without_changing_the_count_rolls_back() {
    let backend = old_store();
    let (stored, before, objects) = (
        stored_items(&backend),
        rows(&backend),
        schema_objects(&backend),
    );

    let error = backend
        .apply_pack_schema(NEW_PLAN, &[], &[CHANGES_A_VALUE])
        .unwrap_err()
        .to_string();

    assert!(
        error.contains(
            "items held 3 rows before the script and 3 after; every row must be identical"
        ),
        "{error}"
    );
    assert_old_shape_kept(&backend, &stored, &before, &objects);
}

#[test]
fn a_script_that_leaves_the_marker_absent_is_refused_and_rolled_back() {
    let backend = old_store();
    let (stored, before, objects) = (
        stored_items(&backend),
        rows(&backend),
        schema_objects(&backend),
    );

    let error = backend
        .apply_pack_schema(NEW_PLAN, &[], &[KEEPS_THE_OLD_CHECK])
        .unwrap_err()
        .to_string();

    assert!(error.contains("lacks the marker"), "{error}");
    assert_old_shape_kept(&backend, &stored, &before, &objects);
}

#[test]
fn a_declaration_whose_rebuilds_omit_its_table_is_refused() {
    let backend = old_store();
    let declaration = PackTableReplacement {
        rebuilds: &["item_notes"],
        ..REPLACEMENT
    };

    let error = backend
        .apply_pack_schema(NEW_PLAN, &[], &[declaration])
        .unwrap_err()
        .to_string();

    assert!(error.contains("must include the table itself"), "{error}");
    assert_eq!(runs(&backend), 0);
}
