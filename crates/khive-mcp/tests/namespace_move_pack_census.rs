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
use khive_db::namespace_move::disposition;
use khive_mcp::server::KhiveMcpServer;
use khive_runtime::{KhiveRuntime, PackRegistry, RuntimeConfig, TelemetryCarrier, TelemetryConfig};

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn every_full_build_pack_table_has_a_move_disposition_or_an_exclusion() {
    let runtime = KhiveRuntime::new(RuntimeConfig {
        db_path: None,
        packs: PackRegistry::discovered_names()
            .into_iter()
            .map(str::to_owned)
            .collect(),
        brain_profile: None,
        telemetry: TelemetryConfig {
            default_carrier: Some(TelemetryCarrier::Ephemeral),
            ..Default::default()
        },
        ..RuntimeConfig::no_embeddings()
    })
    .expect("in-memory runtime");
    let _server = KhiveMcpServer::new(runtime.clone()).expect("every built-in pack boots");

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
