//! Every table a built-in pack creates is classified by the namespace move.
//!
//! `khive-db` cannot see a pack, so a table a pack adds can carry a `namespace`
//! column that the move has no rule for. A source holding rows in such a table
//! then refuses to move, and nothing fails until someone tries. This test boots
//! the full built-in pack set into one store, runs the namespace census over it,
//! and names every table the census finds that the move neither classifies nor
//! excludes.
//!
//! It lives in `khive-mcp` because its full build links the packs and boots
//! them together, which no lower crate can.

#![cfg(feature = "full")]

use khive_db::namespace_census::{census, TABLES_EXCLUDED_FROM_MOVE};
use khive_db::namespace_move::{
    disposition, move_namespace, MoveError, MoveRequest, MoveRoute, SubjectClass,
};
use khive_mcp::{server::KhiveMcpServer, tools::request::RequestParams};
use khive_runtime::{KhiveRuntime, PackRegistry, RuntimeConfig, TelemetryCarrier, TelemetryConfig};
use serde_json::Value;

fn full_server() -> (KhiveRuntime, KhiveMcpServer) {
    let runtime = KhiveRuntime::new(RuntimeConfig {
        db_path: None,
        packs: PackRegistry::discovered_names()
            .into_iter()
            .map(str::to_owned)
            .collect(),
        brain_profile: None,
        actor_id: Some("namespace-move-test".into()),
        telemetry: TelemetryConfig {
            default_carrier: Some(TelemetryCarrier::Ephemeral),
            ..Default::default()
        },
        ..RuntimeConfig::no_embeddings()
    })
    .expect("in-memory runtime");
    let server = KhiveMcpServer::new(runtime.clone()).expect("every built-in pack boots");
    (runtime, server)
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn every_full_build_pack_table_has_a_move_disposition_or_an_exclusion() {
    let (runtime, _server) = full_server();

    let writer = runtime.backend().pool().writer().expect("writer");
    let inventory = writer
        .autocommit(|conn| Ok(census(conn).expect("census")))
        .expect("census scope");

    // The census must contain the tables this guard exists for, or an empty
    // result below would mean the boot applied no pack schema at all.
    for name in [
        "exec_runs",
        "exec_events",
        "git_receipts",
        "tool_policy",
        "tool_grants",
        "gtd_lifecycle_audit",
        "knowledge_eval_runs",
        "comm_topic",
        "comm_maintenance",
        "charter_attempts",
        "charter_commands",
        "charter_definitions",
        "charter_evidence",
        "charter_phases",
        "charter_runs",
        "charter_subjects",
        "charter_vocabularies",
        "charter_waiting_changes",
        "operation_approvals",
        "operation_approver_lists",
        "operation_definitions",
        "operation_namespace_lists",
        "operation_proposals",
        "operation_record_actors",
        "operation_records",
        "operation_scoreboards",
        "operation_slot_decisions",
        "operation_source_orders",
        "operations",
    ] {
        assert!(
            inventory.tables.iter().any(|table| table.name == name),
            "{name} is not in the census, so the boot did not apply its pack's schema"
        );
    }

    let unclassified: Vec<&str> = inventory
        .tables
        .iter()
        .filter(|table| disposition(table).is_none())
        .filter(|table| !TABLES_EXCLUDED_FROM_MOVE.contains(&table.name.as_str()))
        .map(|table| table.name.as_str())
        .collect();
    assert!(
        unclassified.is_empty(),
        "tables the namespace move neither classifies nor excludes: {unclassified:?}"
    );
}

async fn result(server: &KhiveMcpServer, ops: &str) -> Value {
    let response = server
        .dispatch_request_local(RequestParams {
            ops: ops.into(),
            presentation: Some("verbose".into()),
            format: Some("json".into()),
            ..RequestParams::default()
        })
        .await
        .expect("request");
    let response: Value = serde_json::from_str(&response).expect("JSON response");
    assert_eq!(response["results"][0]["ok"], true, "{response}");
    response["results"][0]["result"].clone()
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn empty_pack_tables_allow_a_move_but_an_operation_refuses_before_writes() {
    let (runtime, server) = full_server();
    let route = MoveRoute {
        class: SubjectClass::Note("observation".into()),
        target: "destination".into(),
    };
    result(
        &server,
        r#"create(kind="observation", content="movable note")"#,
    )
    .await;
    let empty = MoveRequest::new("local", vec![route.clone()]);
    let moved = runtime
        .backend()
        .pool()
        .writer()
        .expect("writer")
        .transaction(|conn| Ok(move_namespace(conn, &empty)))
        .expect("transaction")
        .expect("empty pack tables do not block");
    assert_eq!(moved.subjects.get("note:observation"), Some(&1));
    assert_eq!(
        note_namespace_count(&runtime, "destination", "movable note"),
        1
    );
    assert_eq!(note_namespace_count(&runtime, "local", "movable note"), 0);

    let opened = result(&server, "operation.open()").await;
    let operation = opened["operation_id"].as_str().expect("operation id");
    result(&server, &format!(r#"operation.record(operation="{operation}", items=[{{"kind":"fact","key":"fact-1","field":"channel","value":"online"}}])"#)).await;
    result(
        &server,
        r#"create(kind="observation", content="before move")"#,
    )
    .await;
    let before = result(&server, "operation.export_records()").await;
    assert_eq!(
        before["operations"][0]["records"]
            .as_array()
            .expect("records")
            .len(),
        1
    );

    let request = MoveRequest::new("local", vec![route]);
    let error = runtime
        .backend()
        .pool()
        .writer()
        .expect("writer")
        .transaction(|conn| Ok(move_namespace(conn, &request)))
        .expect("transaction")
        .expect_err("the immutable operation must refuse");
    assert!(
        matches!(&error, MoveError::PinnedPackTable { pack, table, rows, reason }
            if *pack == "operation" && (table == "operations" || table == "operation_records" || table == "operation_record_actors")
                && *rows == 1 && !reason.is_empty()),
        "{error}"
    );
    assert!(error.to_string().contains("operation pack"), "{error}");
    assert!(error.to_string().contains("1 row(s)"), "{error}");
    assert_eq!(note_namespace_count(&runtime, "local", "before move"), 1);
    assert_eq!(
        note_namespace_count(&runtime, "destination", "before move"),
        0
    );
    assert_eq!(result(&server, "operation.export_records()").await, before);
}

fn note_namespace_count(runtime: &KhiveRuntime, namespace: &str, content: &str) -> i64 {
    runtime
        .backend()
        .pool()
        .writer()
        .expect("writer")
        .autocommit(|conn| {
            conn.query_row(
                "SELECT COUNT(*) FROM notes WHERE namespace = ?1 AND content = ?2",
                [namespace, content],
                |row| row.get(0),
            )
            .map_err(Into::into)
        })
        .expect("count note")
}

async fn assert_pinned(
    runtime: &KhiveRuntime,
    server: &KhiveMcpServer,
    pack: &str,
    table: &str,
    expected_rows: u64,
) {
    result(
        server,
        r#"create(kind="observation", content="must remain")"#,
    )
    .await;
    let request = MoveRequest::new(
        "local",
        vec![MoveRoute {
            class: SubjectClass::Note("observation".into()),
            target: "destination".into(),
        }],
    );
    let error = runtime
        .backend()
        .pool()
        .writer()
        .expect("writer")
        .transaction(|conn| Ok(move_namespace(conn, &request)))
        .expect("transaction")
        .expect_err("pinned pack state refuses");
    assert!(
        matches!(&error, MoveError::PinnedPackTable { pack: owner, table: actual, rows, reason }
        if *owner == pack && actual == table && *rows == expected_rows && !reason.is_empty()),
        "{error}"
    );
    assert!(
        error.to_string().contains(&format!("{pack} pack")),
        "{error}"
    );
    assert!(
        error
            .to_string()
            .contains(&format!("{expected_rows} row(s)")),
        "{error}"
    );
    assert_eq!(note_namespace_count(runtime, "local", "must remain"), 1);
    assert_eq!(
        note_namespace_count(runtime, "destination", "must remain"),
        0
    );
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn an_operation_definition_without_instances_refuses_the_move() {
    let (runtime, server) = full_server();
    let document = serde_json::json!({"operation_types": [{"id": "permit", "version": 1,
        "slots": [{"name": "office"}],
        "steps": [{"name": "issue", "by": "office", "outcome": true}]}]});
    result(&server, &format!("operation.define(document={document})")).await;
    // The operation type and its inline step type each have a definition row.
    assert_pinned(&runtime, &server, "operation", "operation_definitions", 2).await;
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn an_approver_list_without_operations_refuses_the_move() {
    let (runtime, server) = full_server();
    let document = serde_json::json!({"approver_list": {"version": 1, "approvers": []}});
    result(&server, &format!("operation.define(document={document})")).await;
    assert_pinned(
        &runtime,
        &server,
        "operation",
        "operation_approver_lists",
        1,
    )
    .await;
    let rows: i64 = runtime.backend().pool().writer().unwrap().autocommit(|conn| {
        conn.query_row("SELECT COUNT(*) FROM operation_approver_lists WHERE namespace = ?1 AND version = 1", ["local"], |row| row.get(0)).map_err(Into::into)
    }).unwrap();
    assert_eq!(
        rows, 1,
        "the immutable approver list remains in its source namespace"
    );
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn an_approval_without_other_operation_rows_refuses_the_move() {
    let (runtime, server) = full_server();
    // The approvals table has no foreign keys. Insert a schema-valid approval in isolation
    // so no earlier pinned operation table can mask this table's own move guard.
    runtime.backend().pool().writer().unwrap().autocommit(|conn| {
        conn.execute(
            "INSERT INTO operation_approvals (namespace, definition_id, version, part, part_digest, actor, role, proposal_id, approved_at_us) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            rusqlite::params!["local", "permit", 1, "outcome", "44136fa355b3678a1146ad16f7e8649e94fb4fc21fe77e8310c060f61caaff8a", "actor:reviewer", "reviewer", Option::<String>::None, 1_i64],
        ).map_err(khive_db::error::SqliteError::from)?;
        Ok(())
    }).unwrap();
    assert_pinned(&runtime, &server, "operation", "operation_approvals", 1).await;
    let rows: i64 = runtime.backend().pool().writer().unwrap().autocommit(|conn| {
        conn.query_row("SELECT COUNT(*) FROM operation_approvals WHERE namespace = ?1 AND definition_id = ?2", ["local", "permit"], |row| row.get(0)).map_err(Into::into)
    }).unwrap();
    assert_eq!(
        rows, 1,
        "the immutable approval remains in its source namespace"
    );
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn a_scoreboard_without_other_operation_rows_refuses_the_move() {
    let (runtime, server) = full_server();
    // The scoreboards table has no foreign keys. Insert a schema-valid row in isolation so no
    // earlier pinned operation table can mask this table's own move guard.
    runtime.backend().pool().writer().unwrap().autocommit(|conn| {
        conn.execute(
            "INSERT INTO operation_scoreboards (scoreboard_id, namespace, definition_id, version, definition_digest, label, population_digest, counts, counts_digest, observed_at_us, recorded_by) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            rusqlite::params!["scoreboard-1", "local", "permit", 1, "definition-digest", "waiting_on", "population-digest", "{}", "counts-digest", 1_i64, "actor:reviewer"],
        ).map_err(khive_db::error::SqliteError::from)?;
        Ok(())
    }).unwrap();
    assert_pinned(&runtime, &server, "operation", "operation_scoreboards", 1).await;
    let rows: i64 = runtime.backend().pool().writer().unwrap().autocommit(|conn| {
        conn.query_row("SELECT COUNT(*) FROM operation_scoreboards WHERE namespace = ?1 AND definition_id = ?2", ["local", "permit"], |row| row.get(0)).map_err(Into::into)
    }).unwrap();
    assert_eq!(
        rows, 1,
        "the immutable scoreboard remains in its source namespace"
    );
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn a_charter_vocabulary_refuses_the_move() {
    let (runtime, server) = full_server();
    let source = "vocabulary acme v1\nphrase acme.deploy_gate \"the deployment gate passed\":\n    producer instrument\n    ceiling advisory\n";
    let encoded = serde_json::to_string(source).expect("JSON string");
    result(&server, &format!("charter.vocabulary(source={encoded})")).await;
    assert_pinned(&runtime, &server, "charter", "charter_vocabularies", 1).await;
}
