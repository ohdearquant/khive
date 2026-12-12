//! The SQL an entity filter becomes, read without a database.

use super::*;
use crate::params::{Param, Params};

fn where_of(filter: &EntityFilter) -> (String, Vec<Param>) {
    let mut params = Params::default();
    let sql = entity_where(
        "\"s\".entities",
        "\"s\".entity_aliases",
        "ns",
        filter,
        &mut params,
    );
    (sql, params.values().to_vec())
}

#[test]
fn a_default_filter_reads_live_rows_of_the_one_namespace() {
    let (sql, params) = where_of(&EntityFilter::default());
    assert_eq!(sql, " WHERE e.namespace = ANY($1) AND e.deleted_at IS NULL");
    assert_eq!(params, vec![Param::TextArray(vec!["ns".into()])]);
}

#[test]
fn listed_namespaces_replace_the_argument_and_tombstone_choices_change_the_liveness_term() {
    let filter = EntityFilter {
        namespaces: vec!["a".into(), "b".into()],
        ..Default::default()
    }
    .include_tombstones();
    let (sql, params) = where_of(&filter);
    assert_eq!(sql, " WHERE e.namespace = ANY($1)");
    assert_eq!(params, vec![Param::TextArray(vec!["a".into(), "b".into()])]);
    let (sql, _) = where_of(&EntityFilter::default().tombstoned_only());
    assert!(sql.ends_with(" AND e.deleted_at IS NOT NULL"), "{sql}");
}

#[test]
fn a_name_prefix_is_escaped_and_folded_by_ascii_only() {
    let filter = EntityFilter {
        name_prefix: Some("\u{c4}_B%".into()),
        ..Default::default()
    };
    let (sql, params) = where_of(&filter);
    assert!(sql.contains("lower(e.name) LIKE $2 ESCAPE '\\'"), "{sql}");
    assert_eq!(params[1], Param::Text("\u{c4}\\_b\\%%".into()));
}

#[test]
fn names_fold_by_ascii_and_tags_fold_fully() {
    let filter = EntityFilter {
        names_ci: vec!["\u{c4}BC".into()],
        tags_any: vec!["\u{c4}B".into()],
        ..Default::default()
    };
    let (_, params) = where_of(&filter);
    assert_eq!(params[1], Param::TextArray(vec!["\u{c4}bc".into()]));
    assert_eq!(params[2], Param::TextArray(vec!["\u{e4}b".into()]));
}

#[test]
fn a_grouped_type_map_with_only_empty_groups_matches_nothing() {
    let mut filter = EntityFilter::default();
    filter
        .entity_types_by_kind
        .insert("concept".into(), Vec::new());
    let (sql, params) = where_of(&filter);
    assert!(sql.ends_with(" AND FALSE"), "{sql}");
    assert_eq!(params.len(), 1);
}

#[test]
fn the_legacy_type_fallback_reads_a_string_type_property_only_when_the_column_is_null() {
    let filter = EntityFilter {
        entity_types: vec!["term".into()],
        legacy_entity_type_fallback: true,
        ..Default::default()
    };
    let (sql, _) = where_of(&filter);
    assert!(
        sql.contains("CASE WHEN e.entity_type IS NOT NULL THEN e.entity_type = ANY($2)"),
        "{sql}"
    );
    assert!(
        sql.contains("WHEN jsonb_typeof((e.properties::jsonb) -> 'type') = 'string'"),
        "{sql}"
    );
    let (sql, _) = where_of(&EntityFilter {
        legacy_entity_type_fallback: false,
        ..filter
    });
    assert!(sql.ends_with(" AND e.entity_type = ANY($2)"), "{sql}");
}

#[test]
fn name_or_alias_reads_both_tables_in_the_filter_namespaces() {
    let filter = EntityFilter {
        name_or_alias_exact: Some("Bee".into()),
        ..Default::default()
    };
    let (sql, params) = where_of(&filter);
    assert!(
        sql.contains(
            "FROM \"s\".entities named WHERE named.namespace = ANY($1) AND named.name = $2"
        ),
        "{sql}"
    );
    assert!(
        sql.contains(
            "FROM \"s\".entity_aliases held WHERE held.namespace = ANY($1) AND held.alias = $2"
        ),
        "{sql}"
    );
    assert_eq!(params[1], Param::Text("Bee".into()));
}

#[test]
fn a_null_or_blob_equality_matches_nothing_and_binds_nothing() {
    for value in [SqlValue::Null, SqlValue::Blob(vec![1])] {
        let mut params = Params::default();
        assert_eq!(json_equality("j", "$.a", &value, &mut params), "FALSE");
        assert!(params.values().is_empty());
    }
}

#[test]
fn numbers_compare_as_numbers_and_booleans_as_zero_and_one() {
    let mut params = Params::default();
    let sql = json_equality("j", "$.a.b", &SqlValue::Bool(true), &mut params);
    assert_eq!(
        params.values(),
        [
            Param::TextArray(vec!["a".into(), "b".into()]),
            Param::Int(1)
        ]
    );
    assert!(
        sql.contains("WHEN 'number' THEN ((j #> $1))::numeric = $2"),
        "{sql}"
    );
    assert!(
        sql.contains(
            "WHEN 'boolean' THEN (CASE WHEN (j #> $1) = 'true'::jsonb THEN 1 ELSE 0 END) = $2"
        ),
        "{sql}"
    );
}

#[test]
fn an_all_digit_segment_steps_only_from_an_object() {
    let mut params = Params::default();
    let sql = json_equality("j", "$.a.0", &SqlValue::Integer(5), &mut params);
    assert_eq!(
        params.values(),
        [
            Param::TextArray(vec!["a".into()]),
            Param::TextArray(vec!["a".into(), "0".into()]),
            Param::Int(5)
        ]
    );
    assert!(
        sql.contains(
            "WHEN 'number' THEN ((CASE WHEN jsonb_typeof(j #> $1) = 'object' THEN j #> $2 END))::numeric = $3"
        ),
        "{sql}"
    );
    let mut params = Params::default();
    let sql = json_prefix("j", "$.7", "x", &mut params);
    assert_eq!(
        params.values()[..2],
        [
            Param::TextArray(Vec::new()),
            Param::TextArray(vec!["7".into()])
        ]
    );
    assert!(
        sql.starts_with(
            "(jsonb_typeof((CASE WHEN jsonb_typeof(j #> $1) = 'object' THEN j #> $2 END)) = 'string'"
        ),
        "{sql}"
    );
}

#[test]
fn text_matches_a_json_string_and_object_text_also_matches_the_same_object() {
    let mut params = Params::default();
    let sql = json_equality("j", "$.a", &SqlValue::Text("plain".into()), &mut params);
    assert!(!sql.contains("'object'"), "{sql}");
    assert_eq!(params.values().len(), 2);
    let mut params = Params::default();
    let sql = json_equality(
        "j",
        "$.a",
        &SqlValue::Text("{\"x\": 1}".into()),
        &mut params,
    );
    assert!(
        sql.contains("WHEN 'object' THEN (j #> $1) = ($3)::jsonb"),
        "{sql}"
    );
    assert_eq!(params.values()[2], Param::Text("{\"x\":1}".into()));
}

#[test]
fn paths_the_sqlite_backend_refuses_are_refused_by_name() {
    for path in ["$", "$.", "$.a..b", "a.b", "$.a-b", "$.a b"] {
        assert!(json_path_keys(path).is_none(), "{path}");
        let filter = EntityFilter::default().property_eq(path, SqlValue::Integer(1));
        match validate_paths(&filter, "count_entities") {
            Err(StorageError::InvalidInput { message, .. }) => {
                assert_eq!(message, format!("invalid JSON equality path: {path:?}"))
            }
            other => panic!("expected a refusal, got {other:?}"),
        }
    }
    assert_eq!(
        json_path_keys("$.a_1.B2"),
        Some(vec!["a_1".to_owned(), "B2".to_owned()])
    );
    let filter = EntityFilter::default().property_prefix("$.x-", "p");
    assert!(validate_paths(&filter, "query_entities").is_err());
}

#[test]
fn only_an_exact_id_page_skips_its_total() {
    let ids = vec![uuid::Uuid::new_v4(), uuid::Uuid::new_v4()];
    let filter = EntityFilter {
        ids,
        ..Default::default()
    };
    let page = |offset, limit| PageRequest { offset, limit };
    assert!(is_complete_id_lookup(&filter, &page(0, 2)));
    assert!(!is_complete_id_lookup(&filter, &page(0, 3)));
    assert!(!is_complete_id_lookup(&filter, &page(1, 2)));
    let filter = EntityFilter {
        kinds: vec!["concept".into()],
        ..filter
    };
    assert!(!is_complete_id_lookup(&filter, &page(0, 2)));
}

#[test]
fn an_offset_past_i64_is_refused() {
    let page = PageRequest {
        offset: u64::MAX,
        limit: 1,
    };
    assert!(matches!(
        offset(&page, "query_entities"),
        Err(StorageError::InvalidInput { .. })
    ));
}
