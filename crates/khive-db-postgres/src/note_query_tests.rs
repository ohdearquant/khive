use khive_storage::note::{
    FilterOp, NoteMailboxScope, NoteSeekAfter, NoteStatusSelector, NoteTagMode, NoteTimeOrder,
    PropertyFilter,
};
use khive_storage::{NoteFilter, SortDir, SqlValue, StorageError};
use uuid::Uuid;

use super::{note_where, page_order, text_prefix_upper_bound, validate, NoteRead};
use crate::params::{Param, Params};

const OP: &str = "query_notes_filtered";

fn property(path: &str, op: FilterOp, value: SqlValue) -> NoteFilter {
    NoteFilter {
        property_filters: vec![PropertyFilter {
            json_path: path.into(),
            op,
            value,
        }],
        ..Default::default()
    }
}

fn built(filter: &NoteFilter) -> Result<(String, Params), StorageError> {
    let mut params = Params::default();
    note_where("ns", filter, OP, &mut params).map(|sql| (sql, params))
}

fn invalid_input(result: Result<impl std::fmt::Debug, StorageError>) -> String {
    match result {
        Err(StorageError::InvalidInput { message, .. }) => message,
        other => panic!("expected InvalidInput, got {other:?}"),
    }
}

fn unsupported(result: Result<impl std::fmt::Debug, StorageError>) -> String {
    match result {
        Err(StorageError::Unsupported { message, .. }) => message,
        other => panic!("expected Unsupported, got {other:?}"),
    }
}

#[test]
fn a_plain_read_selects_the_live_notes_of_the_namespace_and_kind() {
    let filter = NoteFilter {
        kind: Some("memory".into()),
        ..Default::default()
    };
    let (sql, params) = built(&filter).unwrap();
    assert_eq!(
        sql,
        " WHERE n.namespace = $1 AND n.deleted_at IS NULL AND n.kind = $2"
    );
    assert_eq!(
        params.values(),
        &[Param::Text("ns".into()), Param::Text("memory".into())]
    );
}

#[test]
fn listed_namespaces_status_and_time_bounds_are_predicates() {
    let filter = NoteFilter {
        namespaces: vec!["a".into(), "b".into()],
        include_deleted: true,
        note_status: Some(NoteStatusSelector::Archived),
        min_created_at: Some(10),
        max_created_at: Some(20),
        max_expires_at: Some(30),
        min_updated_at: Some(5),
        ..Default::default()
    };
    let (sql, params) = built(&filter).unwrap();
    assert_eq!(
        sql,
        " WHERE n.namespace = ANY($1) AND n.updated_at >= $2 AND n.created_at >= $3 \
         AND n.created_at <= $4 AND n.expires_at <= $5 AND n.status = $6"
    );
    assert_eq!(params.values()[5], Param::Text("archived".into()));
    let any = NoteFilter {
        note_status: Some(NoteStatusSelector::Any),
        ..Default::default()
    };
    assert!(!built(&any).unwrap().0.contains("status"));
}

#[test]
fn tags_fold_ascii_case_and_join_by_mode() {
    let filter = NoteFilter {
        tags: vec!["Red".into(), "\u{c9}t\u{e9}".into()],
        tag_mode: NoteTagMode::All,
        ..Default::default()
    };
    let (sql, params) = built(&filter).unwrap();
    assert!(sql.contains(") AND EXISTS ("), "{sql}");
    assert_eq!(
        &params.values()[1..],
        &[
            Param::Text("red".into()),
            Param::Text("\u{c9}t\u{e9}".into())
        ]
    );
    let any = NoteFilter {
        tags: vec!["a".into(), "b".into()],
        ..Default::default()
    };
    assert!(built(&any).unwrap().0.contains(") OR EXISTS ("));
}

#[test]
fn empty_sets_match_nothing_or_everything_as_on_sqlite() {
    let (sql, params) = built(&property("$.a", FilterOp::In(vec![]), SqlValue::Null)).unwrap();
    assert!(sql.ends_with(" AND FALSE"), "{sql}");
    assert_eq!(params.values().len(), 1);
    let (sql, _) = built(&property(
        "$.a",
        FilterOp::NotInOrMissing(vec![]),
        SqlValue::Null,
    ))
    .unwrap();
    assert!(sql.ends_with(" AND TRUE"), "{sql}");
    let (sql, _) = built(&property(
        "$.a",
        FilterOp::TextInOrNonText(vec![]),
        SqlValue::Null,
    ))
    .unwrap();
    assert!(sql.contains("THEN FALSE ELSE TRUE END"), "{sql}");
}

#[test]
fn a_null_in_an_excluded_set_leaves_only_missing_values() {
    let (sql, params) = built(&property(
        "$.a",
        FilterOp::NotInOrMissing(vec![SqlValue::Text("x".into()), SqlValue::Null]),
        SqlValue::Null,
    ))
    .unwrap();
    assert!(sql.ends_with("IS NULL OR json_typeof((n.properties::json #> $2)) = 'null')"));
    assert_eq!(params.values().len(), 2);
}

#[test]
fn malformed_property_filters_are_refused_before_any_read() {
    for path in ["$.a-b", "tags", "$."] {
        let message = invalid_input(built(&property(path, FilterOp::Eq, SqlValue::Integer(1))));
        assert!(message.contains("invalid JSON path"), "{message}");
    }
    for prefix in ["email", ":", "a:b:", ""] {
        let message = invalid_input(built(&property(
            "$.to",
            FilterOp::TextColonPrefixBucketIndexed,
            SqlValue::Text(prefix.into()),
        )));
        assert!(message.contains("trailing colon"), "{prefix}: {message}");
    }
    invalid_input(built(&property(
        "$.to",
        FilterOp::TextStartsWithIndexed,
        SqlValue::Integer(1),
    )));
    let message = invalid_input(built(&property(
        "$.read",
        FilterOp::JsonTypeNeMissing,
        SqlValue::Text("boolean".into()),
    )));
    assert!(message.contains("json_type"), "{message}");
}

#[test]
fn the_rfc3339_filters_and_the_instant_order_are_refused_by_name() {
    for op in [
        FilterOp::Rfc3339Valid,
        FilterOp::Rfc3339Gte,
        FilterOp::Rfc3339Lte,
        FilterOp::Rfc3339LteOrInvalid,
        FilterOp::StrictRfc3339Valid,
        FilterOp::StrictRfc3339Lte,
    ] {
        let message = unsupported(built(&property("$.due", op, SqlValue::Null)));
        assert!(message.contains("Rfc3339"), "{message}");
    }
    let instant = NoteFilter {
        order_by: Some(("$.due".into(), SortDir::Asc)),
        order_by_instant: true,
        ..Default::default()
    };
    for read in [NoteRead::Counted, NoteRead::CountFree] {
        unsupported(validate(&instant, OP, read, false));
    }
}

#[test]
fn field_combinations_sqlite_refuses_are_refused() {
    let timed = NoteFilter {
        time_order: Some(NoteTimeOrder::UpdatedAt),
        order_by: Some(("$.a".into(), SortDir::Asc)),
        ..Default::default()
    };
    invalid_input(validate(&timed, OP, NoteRead::Counted, false));
    let sequence_timed = NoteFilter {
        time_order: Some(NoteTimeOrder::UpdatedAt),
        ..Default::default()
    };
    invalid_input(validate(&sequence_timed, OP, NoteRead::Sequence, false));
    assert!(validate(&sequence_timed, OP, NoteRead::Counted, false).is_ok());

    let unordered = NoteFilter {
        unordered: true,
        ..Default::default()
    };
    invalid_input(validate(&unordered, OP, NoteRead::Counted, false));
    invalid_input(validate(&unordered, OP, NoteRead::Bounded, false));
    assert!(validate(&unordered, OP, NoteRead::CountFree, false).is_ok());

    let after = NoteFilter {
        after: Some(NoteSeekAfter {
            created_at: 1,
            id: Uuid::nil(),
        }),
        ..Default::default()
    };
    invalid_input(validate(&after, OP, NoteRead::Counted, false));
    invalid_input(validate(&after, OP, NoteRead::CountFree, true));
    assert!(validate(&after, OP, NoteRead::CountFree, false).is_ok());

    let descending_instant = NoteFilter {
        order_by: Some(("$.due".into(), SortDir::Desc)),
        order_by_instant: true,
        ..Default::default()
    };
    let message = invalid_input(validate(&descending_instant, OP, NoteRead::Counted, false));
    assert!(message.contains("ascending"), "{message}");

    let ordered = NoteFilter {
        order_by: Some(("$.a".into(), SortDir::Asc)),
        ..Default::default()
    };
    invalid_input(validate(&ordered, OP, NoteRead::Sequence, false));
    // Counts ignore ordering, as on SQLite.
    assert!(validate(&timed, OP, NoteRead::Count, false).is_ok());
}

#[test]
fn pages_keep_the_sqlite_orders() {
    let order = |filter: &NoteFilter, read| {
        let mut params = Params::default();
        page_order(filter, read, OP, &mut params).unwrap()
    };
    assert_eq!(
        order(&NoteFilter::default(), NoteRead::Counted).as_deref(),
        Some("n.created_at DESC, n.id ASC")
    );
    let expiring = NoteFilter {
        time_order: Some(NoteTimeOrder::ExpiresAt),
        ..Default::default()
    };
    assert_eq!(
        order(&expiring, NoteRead::Bounded).as_deref(),
        Some("n.expires_at ASC NULLS FIRST, n.id ASC")
    );
    let unordered = NoteFilter {
        unordered: true,
        ..Default::default()
    };
    assert_eq!(order(&unordered, NoteRead::CountFree), None);
    let by_rank = NoteFilter {
        order_by: Some(("$.rank".into(), SortDir::Desc)),
        ..Default::default()
    };
    assert!(order(&by_rank, NoteRead::Counted)
        .unwrap()
        .ends_with("COLLATE \"C\" DESC, n.id DESC"));
    assert!(order(&by_rank, NoteRead::Bounded)
        .unwrap()
        .ends_with("COLLATE \"C\" DESC, n.id ASC"));
}

#[test]
fn the_mailbox_scope_binds_the_actor_once() {
    let filter = NoteFilter {
        mailbox: Some(NoteMailboxScope {
            actor_id: "lambda:x".into(),
            legacy_local: true,
        }),
        ..Default::default()
    };
    let (sql, params) = built(&filter).unwrap();
    assert!(sql.contains("(n.kind <> 'message' OR "), "{sql}");
    assert_eq!(params.values()[1], Param::Text("lambda:x".into()));
    assert_eq!(sql.matches("= $2").count(), 2, "{sql}");
}

#[test]
fn a_prefix_bound_increments_the_last_code_point() {
    assert_eq!(text_prefix_upper_bound("email:").as_deref(), Some("email;"));
    assert_eq!(
        text_prefix_upper_bound("a\u{d7ff}").as_deref(),
        Some("a\u{e000}")
    );
    assert_eq!(text_prefix_upper_bound("b\u{10ffff}").as_deref(), Some("c"));
    assert_eq!(text_prefix_upper_bound(""), None);
    assert_eq!(text_prefix_upper_bound("\u{10ffff}"), None);
}
