//! Live tests for the Postgres pool registry (ADR-228): bindings opened with one set of
//! connection settings share one pool, and a pooled connection carries no binding, claim,
//! search_path or role from one checkout to the next.
//!
//! The live tests run against direct Postgres and a transaction-mode connection pooler through
//! `KHIVE_TEST_POSTGRES_URL`. The source scan at the end runs without a database.

#![cfg(feature = "postgres")]

mod common;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use common::{drop_schema, fresh_schema, live_url, take_test_claim};
use khive_db_postgres::{
    OpenMode, OpenOptions, PoolStatus, PostgresPools, PostgresStore, PostgresStores,
    WRITER_CLAIM_TABLE,
};
use khive_storage::{
    same_store, Entity, EntityStore, PostgresUrl, SqlAccess, SqlStatement, SqlValue, StorageError,
};
use serde_json::json;
use uuid::Uuid;

/// The search_path, the current role and the session role, as `search_path|current|session`.
const SESSION_STATE_SQL: &str = "SELECT current_setting('search_path') || '|' || \
     current_user::text || '|' || session_user::text";

fn sample_entity(name: &str) -> Entity {
    Entity {
        id: Uuid::new_v4(),
        namespace: "default".to_owned(),
        kind: "concept".to_owned(),
        entity_type: Some("pools_test".to_owned()),
        name: name.to_owned(),
        description: Some("pool registry test entity".to_owned()),
        properties: Some(json!({"source": "pools_test"})),
        tags: vec!["pools".to_owned()],
        created_at: 1_000,
        updated_at: 1_000,
        version: 1,
        deleted_at: None,
        merged_into: None,
        merge_event_id: None,
        content_ref: None,
        aliases: Vec::new(),
    }
}

async fn admin_for(url: &PostgresUrl, schema: &str) -> PostgresStore {
    PostgresStore::open(url, schema, OpenMode::ReadWrite)
        .await
        .expect("open admin")
}

async fn open_on(
    pools: &PostgresPools,
    url: &PostgresUrl,
    schema: &str,
    cap: usize,
) -> PostgresStores {
    pools
        .open(
            url,
            schema,
            OpenMode::ReadWrite,
            &OpenOptions::default(),
            cap,
        )
        .await
        .expect("open a binding on the registry")
}

/// The session state a pooled connection of `stores` reports through a plain read.
async fn pooled_session_state(stores: &PostgresStores) -> String {
    let sql: Arc<dyn SqlAccess> = stores.sql_access();
    let mut reader = sql.reader().await.expect("reader");
    let value = reader
        .query_scalar(SqlStatement::new(SESSION_STATE_SQL, vec![]))
        .await
        .expect("read the session state")
        .expect("one value");
    drop(reader);
    match value {
        SqlValue::Text(text) => text,
        other => panic!("expected the session state as text, got {other:?}"),
    }
}

/// The session state of a connection of its own, opened with the same settings.
async fn own_connection_state(admin: &mut PostgresStore, local_search_path: bool) -> String {
    let transaction = admin.read_transaction().await.expect("read");
    if local_search_path {
        transaction
            .batch_execute("SET LOCAL search_path = pg_catalog")
            .await
            .expect("set a local search_path");
    }
    let rows = transaction
        .query_typed(SESSION_STATE_SQL, &[])
        .await
        .expect("read the session state");
    let value: String = rows[0].get(0);
    transaction.commit().await.expect("commit the read");
    value
}

async fn delete_claim_row(admin: &mut PostgresStore, project: &str) {
    let schema = admin.schema().to_owned();
    let transaction = admin
        .write_transaction("delete_claim_row")
        .await
        .expect("admin write");
    transaction
        .batch_execute(&format!(
            "DELETE FROM \"{schema}\".{WRITER_CLAIM_TABLE} WHERE project = '{project}'"
        ))
        .await
        .expect("delete the claim row");
    transaction.commit().await.expect("commit the delete");
}

fn assert_not_taken(err: StorageError) {
    match err {
        StorageError::Conflict { message, .. } => {
            assert!(message.contains("has not taken"), "{message}");
            assert!(!message.to_ascii_lowercase().contains("lost"), "{message}");
        }
        other => panic!("expected a not-taken claim refusal, got {other:?}"),
    }
}

fn assert_lost(err: StorageError, project: &str) {
    match err {
        StorageError::Conflict { message, .. } => {
            assert!(message.contains(project), "{message}");
            assert!(message.to_ascii_lowercase().contains("lost"), "{message}");
        }
        other => panic!("expected a lost claim refusal, got {other:?}"),
    }
}

#[tokio::test]
async fn two_schemas_on_one_url_share_one_pool_and_the_second_open_connects_nothing() {
    let Some(url) = live_url() else { return };
    let schema_a = fresh_schema("pools_share_a");
    let schema_b = fresh_schema("pools_share_b");
    let mut admin_a = admin_for(&url, &schema_a).await;
    let mut admin_b = admin_for(&url, &schema_b).await;

    let pools = PostgresPools::new();
    let a = open_on(&pools, &url, &schema_a, PostgresPools::DEFAULT_CAP).await;
    assert_eq!(pools.pool_count(), 1);
    assert_eq!(
        a.pool_status(),
        PoolStatus {
            open: 1,
            idle: 1,
            cap: 4
        },
        "the first open connects once"
    );

    let b = open_on(&pools, &url, &schema_b, PostgresPools::DEFAULT_CAP).await;
    assert_eq!(
        pools.pool_count(),
        1,
        "a second schema on the same settings takes no pool of its own"
    );
    assert_eq!(
        b.pool_status(),
        PoolStatus {
            open: 1,
            idle: 1,
            cap: 4
        },
        "the second open connects nothing"
    );

    // Each binding reads and writes its own schema over the shared connection.
    take_test_claim(&a, "pools-share-a", "a").await;
    take_test_claim(&b, "pools-share-b", "b").await;
    let in_a = sample_entity("only-in-a");
    a.upsert_entity(in_a.clone()).await.expect("write A");
    let in_b = sample_entity("only-in-b");
    b.upsert_entity(in_b.clone()).await.expect("write B");
    assert_eq!(
        a.get_entity(in_a.id)
            .await
            .expect("read A")
            .expect("A's row")
            .name,
        "only-in-a"
    );
    assert!(
        b.get_entity(in_a.id).await.expect("read B").is_none(),
        "B reads its own schema, not A's"
    );
    assert!(
        a.get_entity(in_b.id).await.expect("read A").is_none(),
        "A reads its own schema, not B's"
    );
    assert_eq!(
        a.pool_status(),
        PoolStatus {
            open: 1,
            idle: 1,
            cap: 4
        },
        "calls one after another reuse the one connection"
    );

    // The store identity names the server, database and schema: two schemas are two stores,
    // and one schema reached through another registry's pool is the same store.
    assert!(!same_store(&a, &b));
    let other_pools = PostgresPools::new();
    let a_elsewhere = open_on(&other_pools, &url, &schema_a, 1).await;
    assert!(same_store(&a, &a_elsewhere));
    assert!(!same_store(&a_elsewhere, &b));
    drop(a_elsewhere);
    drop(other_pools);

    drop(a);
    drop(b);
    drop(pools);
    drop_schema(&mut admin_a).await;
    drop_schema(&mut admin_b).await;
}

#[tokio::test]
async fn a_write_on_a_connection_another_binding_used_checks_its_own_claim() {
    let Some(url) = live_url() else { return };
    let schema_a = fresh_schema("pools_claim_a");
    let schema_b = fresh_schema("pools_claim_b");
    let mut admin_a = admin_for(&url, &schema_a).await;
    let mut admin_b = admin_for(&url, &schema_b).await;

    // Cap 1: every call of both bindings runs on the one connection.
    let pools = PostgresPools::new();
    let a = open_on(&pools, &url, &schema_a, 1).await;
    let b = open_on(&pools, &url, &schema_b, 1).await;

    take_test_claim(&a, "pools-claim-a", "a").await;
    a.upsert_entity(sample_entity("a-first"))
        .await
        .expect("A writes under its claim");

    // B has taken no claim. The connection last ran A's claimed write, and B is refused by name.
    let unclaimed = sample_entity("b-unclaimed");
    assert_not_taken(
        b.upsert_entity(unclaimed.clone())
            .await
            .expect_err("B has taken no claim"),
    );
    assert!(b.get_entity(unclaimed.id).await.expect("read B").is_none());

    take_test_claim(&b, "pools-claim-b", "b").await;
    b.upsert_entity(sample_entity("b-first"))
        .await
        .expect("B writes under its own claim");

    // B's claim row goes; A's stays. B's next write on the same connection is refused as lost.
    delete_claim_row(&mut admin_b, "pools-claim-b").await;
    let after_loss = sample_entity("b-after-loss");
    assert_lost(
        b.upsert_entity(after_loss.clone())
            .await
            .expect_err("B lost its claim"),
        "pools-claim-b",
    );
    assert!(b.get_entity(after_loss.id).await.expect("read B").is_none());
    assert!(b.writer_claim_status().is_lost());

    // A's claim is untouched, so A still writes, into its own schema, on that connection.
    let a_second = sample_entity("a-second");
    a.upsert_entity(a_second.clone())
        .await
        .expect("A still writes under its claim");
    assert!(a.writer_claim_status().is_held());
    assert!(a.get_entity(a_second.id).await.expect("read A").is_some());
    assert!(b.get_entity(a_second.id).await.expect("read B").is_none());
    assert_eq!(
        a.pool_status(),
        PoolStatus {
            open: 1,
            idle: 1,
            cap: 1
        }
    );

    drop(a);
    drop(b);
    drop(pools);
    drop_schema(&mut admin_a).await;
    drop_schema(&mut admin_b).await;
}

#[tokio::test]
async fn checkouts_leave_the_session_search_path_and_role_unchanged() {
    let Some(url) = live_url() else { return };
    let schema_a = fresh_schema("pools_session_a");
    let schema_b = fresh_schema("pools_session_b");
    let mut admin_a = admin_for(&url, &schema_a).await;
    let mut admin_b = admin_for(&url, &schema_b).await;

    // What a connection of its own reports, and a control that the read sees a changed search_path.
    let expected = own_connection_state(&mut admin_a, false).await;
    let changed = own_connection_state(&mut admin_a, true).await;
    assert_ne!(
        expected, changed,
        "the state read must see a search_path change"
    );
    assert!(changed.starts_with("pg_catalog|"), "{changed}");

    let pools = PostgresPools::new();
    let a = open_on(&pools, &url, &schema_a, 1).await;
    let b = open_on(&pools, &url, &schema_b, 1).await;
    take_test_claim(&a, "pools-session-a", "a").await;
    take_test_claim(&b, "pools-session-b", "b").await;
    assert_eq!(pooled_session_state(&a).await, expected, "after the opens");

    // A committed write unit sets its search_path for its own transaction only.
    let unit = a.write_unit().await.expect("A's write unit");
    unit.upsert_entity(sample_entity("in-a-unit"))
        .await
        .expect("write in A's unit");
    unit.commit().await.expect("commit A's unit");
    assert_eq!(
        pooled_session_state(&b).await,
        expected,
        "after A's committed unit, read through B"
    );

    // A unit dropped without commit leaves nothing either.
    let dropped = b.write_unit().await.expect("B's write unit");
    dropped
        .upsert_entity(sample_entity("in-b-dropped-unit"))
        .await
        .expect("write in B's unit");
    drop(dropped);
    assert_eq!(
        pooled_session_state(&a).await,
        expected,
        "after B's dropped unit, read through A"
    );

    // Per-call writes and reads of both bindings.
    let row = sample_entity("per-call-a");
    a.upsert_entity(row.clone())
        .await
        .expect("A per-call write");
    b.upsert_entity(sample_entity("per-call-b"))
        .await
        .expect("B per-call write");
    assert!(b.get_entity(row.id).await.expect("read B").is_none());
    assert_eq!(
        pooled_session_state(&b).await,
        expected,
        "after per-call writes"
    );
    assert_eq!(
        a.pool_status(),
        PoolStatus {
            open: 1,
            idle: 1,
            cap: 1
        },
        "every call above ran on the one connection"
    );

    drop(a);
    drop(b);
    drop(pools);
    drop_schema(&mut admin_a).await;
    drop_schema(&mut admin_b).await;
}

#[tokio::test]
async fn a_fifth_concurrent_checkout_on_a_shared_pool_of_four_times_out_by_name() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("pools_fifth");
    let mut admin = admin_for(&url, &schema).await;

    // Five bindings on one pool of four. Each open checks one connection out and back.
    let pools = PostgresPools::new();
    let mut handles = Vec::new();
    for _ in 0..5 {
        handles.push(open_on(&pools, &url, &schema, PostgresPools::DEFAULT_CAP).await);
    }
    assert_eq!(pools.pool_count(), 1);
    assert_eq!(
        handles[0].pool_status(),
        PoolStatus {
            open: 1,
            idle: 1,
            cap: 4
        }
    );

    // Four bindings each hold a connection in an open write unit.
    let mut units = Vec::new();
    for (index, handle) in handles.iter().take(4).enumerate() {
        take_test_claim(handle, &format!("pools-fifth-{index}"), "holder").await;
        let unit = handle.write_unit().await.expect("hold a connection");
        unit.upsert_entity(sample_entity(&format!("held-{index}")))
            .await
            .expect("write in the held unit");
        units.push(unit);
    }
    assert_eq!(
        handles[0].pool_status(),
        PoolStatus {
            open: 4,
            idle: 0,
            cap: 4
        }
    );

    // The fifth binding's read waits its checkout timeout and is refused by name.
    let fifth = handles[4].with_checkout_timeout(Duration::from_millis(300));
    let started = Instant::now();
    let err = fifth
        .get_entity(Uuid::new_v4())
        .await
        .expect_err("a fifth checkout on a pool of four must time out");
    let elapsed = started.elapsed();
    assert!(elapsed >= Duration::from_millis(250), "waited {elapsed:?}");
    assert!(elapsed < Duration::from_secs(2), "waited {elapsed:?}");
    match err {
        StorageError::Pool { operation, message } => {
            assert_eq!(operation, "postgres_pool_checkout");
            assert!(message.contains("cap 4"), "{message}");
            assert!(message.contains("300ms"), "{message}");
        }
        other => panic!("expected a named pool checkout timeout, got {other:?}"),
    }

    // One unit returns its connection, and the fifth binding's read goes through.
    let first = units.remove(0);
    first.commit().await.expect("commit the first unit");
    assert!(fifth
        .get_entity(Uuid::new_v4())
        .await
        .expect("read after a connection came back")
        .is_none());
    for unit in units {
        unit.commit().await.expect("commit a held unit");
    }
    assert_eq!(
        handles[0].pool_status(),
        PoolStatus {
            open: 4,
            idle: 4,
            cap: 4
        }
    );

    drop(fifth);
    drop(handles);
    drop(pools);
    drop_schema(&mut admin).await;
}

/// Every statement in `source` that would change a connection's session rather than one
/// transaction: `SET`, `RESET` or `DISCARD` at the start of a statement (other than `SET LOCAL`,
/// `SET TRANSACTION` and `SET CONSTRAINTS`), and `set_config` whose third argument is not
/// `true`. Lines that are Rust comments are skipped.
fn session_statements(source: &str) -> Vec<String> {
    let text: String = source
        .lines()
        .filter(|line| !line.trim_start().starts_with("//"))
        .map(|line| format!("{line}\n"))
        .collect::<String>()
        .to_ascii_lowercase();
    let bytes = text.as_bytes();
    let mut found = Vec::new();

    let mut from = 0;
    while let Some(offset) = text[from..].find("set_config(") {
        let open = from + offset + "set_config".len();
        let mut depth = 0usize;
        let mut close = open;
        for (index, byte) in bytes.iter().enumerate().skip(open) {
            match byte {
                b'(' => depth += 1,
                b')' => {
                    depth -= 1;
                    if depth == 0 {
                        close = index;
                        break;
                    }
                }
                _ => {}
            }
        }
        let args = &text[open + 1..close];
        let mut parts = Vec::new();
        let mut level = 0usize;
        let mut start = 0;
        for (index, byte) in args.bytes().enumerate() {
            match byte {
                b'(' => level += 1,
                b')' => level = level.saturating_sub(1),
                b',' if level == 0 => {
                    parts.push(args[start..index].trim());
                    start = index + 1;
                }
                _ => {}
            }
        }
        parts.push(args[start..].trim());
        if parts.len() != 3 || parts[2] != "true" {
            found.push(format!("set_config({args})"));
        }
        from = close.max(open + 1);
    }

    for keyword in ["set", "reset", "discard"] {
        let mut from = 0;
        while let Some(offset) = text[from..].find(keyword) {
            let at = from + offset;
            from = at + keyword.len();
            let after_escape =
                at >= 2 && matches!(bytes[at - 1], b'n' | b't') && bytes[at - 2] == b'\\';
            let before_is_word = at > 0 && !after_escape && {
                let previous = bytes[at - 1];
                previous.is_ascii_alphanumeric() || previous == b'_'
            };
            let after = bytes.get(at + keyword.len()).copied().unwrap_or(b' ');
            if before_is_word || !after.is_ascii_whitespace() {
                continue;
            }
            let next: String = text[at + keyword.len()..]
                .trim_start()
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                .collect();
            if keyword == "set" && matches!(next.as_str(), "local" | "transaction" | "constraints")
            {
                continue;
            }
            // The statement starts here when the previous character, past whitespace, backslash
            // line continuations and \\n or \\t escapes, opens a string or ends a statement.
            let mut index = at;
            let starts_statement = loop {
                if index == 0 {
                    break true;
                }
                let previous = bytes[index - 1];
                if previous.is_ascii_whitespace() || previous == b'\\' {
                    index -= 1;
                    continue;
                }
                if (previous == b'n' || previous == b't') && index >= 2 && bytes[index - 2] == b'\\'
                {
                    index -= 2;
                    continue;
                }
                break matches!(previous, b'"' | b';' | b'(');
            };
            if starts_statement {
                let end = text[at..].find('\n').map_or(text.len(), |n| at + n);
                found.push(text[at..end].trim().to_owned());
            }
        }
    }
    found
}

/// The Rust sources under `dir` that build into the library. Unit-test files (`*_tests.rs`)
/// are left out: they hold refusal lists that name session statements as patterns.
fn rust_sources(dir: &Path, files: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).expect("read a source directory") {
        let path = entry.expect("a directory entry").path();
        if path.is_dir() {
            rust_sources(&path, files);
        } else if path.extension().is_some_and(|ext| ext == "rs")
            && !path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.ends_with("_tests.rs"))
        {
            files.push(path);
        }
    }
}

#[test]
fn session_statement_scan_flags_session_settings_and_passes_transaction_settings() {
    for flagged in [
        "x(\"SET search_path = tenant\")",
        "x(\"SET ROLE tenant_a\")",
        "x(\"SET SESSION AUTHORIZATION tenant_a\")",
        "x(\"RESET ROLE\")",
        "x(\"DISCARD ALL\")",
        "x(\"BEGIN;\\nSET statement_timeout = 0\")",
        "x(\"SELECT set_config('search_path', $1, false)\")",
        "x(\"SELECT set_config('role', $1, $2)\")",
    ] {
        assert_eq!(session_statements(flagged).len(), 1, "must flag: {flagged}");
    }
    for passed in [
        "x(\"SET LOCAL search_path = pg_catalog\")",
        "x(\"SET TRANSACTION ISOLATION LEVEL SERIALIZABLE\")",
        "x(\"SET CONSTRAINTS ALL DEFERRED\")",
        "x(\"UPDATE t SET a = 1\")",
        "x(\"UPDATE {notes} \\\n     SET status = 'deleted'\")",
        "x(\"SELECT set_config('statement_timeout', $1, true)\")",
        "// a comment naming SET ROLE",
        "x(\"SELECT offset FROM reset_log\")",
    ] {
        assert!(session_statements(passed).is_empty(), "must pass: {passed}");
    }
}

#[test]
fn no_source_of_this_crate_changes_a_pooled_connections_session() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    rust_sources(&src, &mut files);
    assert!(files.len() >= 20, "read {} source files", files.len());

    let mut local_settings = 0usize;
    let mut transaction_set_config = 0usize;
    let mut offenders = Vec::new();
    for file in &files {
        let source = std::fs::read_to_string(file).expect("read a source file");
        let lowered = source.to_ascii_lowercase();
        local_settings += lowered.matches("set local ").count();
        transaction_set_config += lowered.matches("set_config(").count();
        for statement in session_statements(&source) {
            offenders.push(format!("{}: {statement}", file.display()));
        }
    }
    // The scan reads the statements it is meant to judge: the crate sets search_path locally in
    // its write units and statement_timeout through set_config.
    assert!(
        local_settings >= 3,
        "found {local_settings} SET LOCAL statements"
    );
    assert!(
        transaction_set_config >= 1,
        "found {transaction_set_config} set_config calls"
    );
    assert!(
        offenders.is_empty(),
        "statements that change a pooled connection's session:\n{}",
        offenders.join("\n")
    );
}
