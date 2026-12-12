//! The owner of a pinned table comes from its disposition, not its name.

use super::tests::{migrated, route, seed_note};
use super::{disposition, move_namespace, MoveError, MoveRequest, TableDisposition};
use crate::namespace_census::NamespaceTable;

#[test]
fn pinned_tables_declare_their_owning_pack() {
    for (pack, names) in [
        (
            "operation",
            &[
                "operation_approvals",
                "operation_approver_lists",
                "operation_definitions",
                "operations",
                "operation_records",
                "operation_record_actors",
                "operation_slot_decisions",
                "operation_source_orders",
                "operation_namespace_lists",
                "operation_proposals",
                "operation_scoreboards",
            ][..],
        ),
        (
            "charter",
            &[
                "charter_definitions",
                "charter_subjects",
                "charter_runs",
                "charter_phases",
                "charter_evidence",
                "charter_attempts",
                "charter_commands",
                "charter_vocabularies",
                "charter_waiting_changes",
            ][..],
        ),
    ] {
        for name in names {
            let table = NamespaceTable {
                name: (*name).to_owned(),
                virtual_table: false,
            };
            assert!(
                matches!(disposition(&table), Some(TableDisposition::PinnedPack { pack: owner, .. }) if owner == pack),
                "{name} should be pinned by {pack}"
            );
        }
    }
}

#[test]
fn pinned_pack_refusal_carries_the_owner_and_leaves_the_source_unchanged() {
    for (table, pack, reason) in [
        (
            "operations",
            "operation",
            "operation headers are append-only and pin their definition namespace",
        ),
        (
            "charter_runs",
            "charter",
            "charter run namespace and pins are immutable",
        ),
    ] {
        let conn = migrated();
        seed_note(&conn, "n1", "source", "observation");
        conn.execute_batch(&format!(
            "CREATE TABLE {table} (namespace TEXT NOT NULL); \
             INSERT INTO {table} VALUES ('source'), ('source'), ('elsewhere');"
        ))
        .expect("pack table and rows");
        let request = MoveRequest::new("source", vec![route("note:observation", "target")]);
        let error = move_namespace(&conn, &request).expect_err("pinned rows refuse the move");
        assert_eq!(error.to_string(), format!(
            "{pack} pack table {table} holds 2 row(s) in the source namespace and cannot move: {reason}"
        ));
        match error {
            MoveError::PinnedPackTable {
                pack: owner,
                table: found,
                rows,
                reason: detail,
            } => {
                assert_eq!(
                    (owner, found.as_str(), rows, detail),
                    (pack, table, 2, reason)
                );
            }
            other => panic!("expected a pinned-pack refusal, got {other}"),
        }
        let namespace: String = conn
            .query_row("SELECT namespace FROM notes WHERE id='n1'", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(namespace, "source", "the refusal writes nothing");
    }
}

#[test]
fn a_third_owner_is_not_inferred_from_a_table_name() {
    let error = MoveError::PinnedPackTable {
        pack: "archive",
        table: "charter_lookalike".into(),
        rows: 3,
        reason: "history is pinned",
    };
    assert_eq!(
        error.to_string(),
        "archive pack table charter_lookalike holds 3 row(s) in the source namespace and cannot move: history is pinned"
    );
}
