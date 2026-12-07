use super::*;
use crate::atomic_plan::AffectedRowGuard;

fn id(n: u128) -> uuid::Uuid {
    uuid::Uuid::from_u128(n)
}

#[test]
fn a_storage_error_names_its_statement_and_drops_the_message() {
    let failure = AtomicOpFailure::SqlError {
        statement_label: Some("entity-key-add-live".into()),
        message: "UNIQUE constraint failed: SELECT 1 FROM entity_keys WHERE key = 'x'".into(),
    };
    let shown = failure.to_string();
    assert_eq!(shown, "entity-key-add-live failed in storage");
    for hidden in ["UNIQUE", "SELECT", "entity_keys"] {
        assert!(!shown.contains(hidden), "{shown}");
    }
    // Debug keeps the message for logs.
    assert!(format!("{failure:?}").contains("UNIQUE constraint failed"));

    let unlabelled = AtomicOpFailure::SqlError {
        statement_label: None,
        message: "no such table: entities".into(),
    };
    assert_eq!(
        unlabelled.to_string(),
        "an unlabelled statement failed in storage"
    );
}

#[test]
fn schema_guard_refusal_returns_only_fixed_dependency_cycle_phrases() {
    for phrase in [
        "task properties.depends_on dependency cycle",
        "task depends_on edge dependency cycle",
    ] {
        let storage = AtomicOpFailure::SqlError {
            statement_label: Some("task-insert".into()),
            message: format!("constraint failed: {phrase} while committing task-insert"),
        };
        assert_eq!(storage.schema_guard_refusal(), Some(phrase));
    }
    let unrelated = AtomicOpFailure::SqlError {
        statement_label: Some("task-insert".into()),
        message: "unrelated constraint details".into(),
    };
    assert_eq!(unrelated.schema_guard_refusal(), None);
    let affected_row_guard = AtomicOpFailure::GuardFailed {
        statement_label: Some("task depends_on edge dependency cycle".into()),
        expected: AffectedRowGuard::exactly(1),
        observed: 0,
    };
    assert_eq!(affected_row_guard.schema_guard_refusal(), None);
}

#[test]
fn a_failed_guard_names_its_statement_and_the_rows_it_expected() {
    let held = AtomicOpFailure::GuardFailed {
        statement_label: Some("entity-key-add-held".into()),
        expected: AffectedRowGuard::exactly(1),
        observed: 0,
    };
    assert_eq!(
        held.to_string(),
        "entity-key-add-held affected 0 row(s) where 1 were expected"
    );
    let rewire = AtomicOpFailure::GuardFailed {
        statement_label: None,
        expected: AffectedRowGuard::at_least_one(),
        observed: 0,
    };
    assert_eq!(
        rewire.to_string(),
        "an unlabelled statement affected 0 row(s) where at least 1 were expected"
    );
    let range = AtomicOpFailure::GuardFailed {
        statement_label: Some("rewire".into()),
        expected: AffectedRowGuard {
            expected_min: 1,
            expected_max: Some(3),
        },
        observed: 5,
    };
    assert_eq!(
        range.to_string(),
        "rewire affected 5 row(s) where 1 to 3 were expected"
    );
}

#[test]
fn a_key_conflict_does_not_name_the_record_that_holds_the_key() {
    let holder = id(7);
    let failure = AtomicOpFailure::RestoreKeyConflict(EntityRestoreKeyConflict {
        target_id: id(1),
        taken_keys: vec![khive_storage::entity::EntityKeyHolder {
            kind: "concept".into(),
            key: "form:A@1".into(),
            holder_id: holder,
        }],
    });
    let shown = failure.to_string();
    assert!(!shown.contains(&holder.to_string()), "{shown}");
    assert_eq!(
        shown,
        format!("1 key(s) of {} are held by other records", id(1))
    );

    let note = AtomicOpFailure::NoteConflict(crate::note_write::NoteWriteConflict::Key {
        key: "daily".into(),
        existing_id: holder.to_string(),
        equal: None,
    });
    let shown = note.to_string();
    assert!(!shown.contains(&holder.to_string()), "{shown}");
    assert_eq!(shown, "note key daily is held by another note");
}

#[test]
fn version_and_snapshot_conflicts_name_what_moved() {
    assert_eq!(
        AtomicOpFailure::EntityConflict(crate::entity_write::EntityVersionConflict {
            expected: 2,
            current: 3,
        })
        .to_string(),
        "an entity is at version 3, not the expected 2"
    );
    assert_eq!(
        AtomicOpFailure::OwnerSnapshotConflict {
            target_id: id(2),
            kind: "concept".into(),
        }
        .to_string(),
        format!(
            "the concept record {} changed after the write was checked",
            id(2)
        )
    );
    assert_eq!(
        AtomicOpFailure::PreimageMismatch {
            target_id: id(3),
            field_path: "properties.status".into(),
        }
        .to_string(),
        format!(
            "{} changed at properties.status after the write was planned",
            id(3)
        )
    );
}
