use khive_brain_core::{
    compute_query_class, MAX_RECALL_QUERY_ARRAY_BYTES, MAX_RECALL_QUERY_ARRAY_TERMS,
};
use khive_runtime::{Namespace, PackRuntime, RuntimeError};
use khive_storage::{SqlStatement, SqlValue};
use serde_json::{json, Value};

use super::{create_test_entity, empty_registry, make_pack};

#[tokio::test]
async fn record_serve_preserves_array_and_scalar_query_evidence() {
    let (pack, runtime) = make_pack();
    let registry = empty_registry();
    let token = runtime.authorize(Namespace::local()).unwrap();
    let target = create_test_entity(&runtime, &token).await;
    let common = compute_query_class("a b");
    let literal = r#"["a\nb"]"#;
    let escaped = ["a\nb", "é\"c\\d"];
    let escaped_json = serde_json::to_string(&escaped).unwrap();
    let escaped_class = compute_query_class("a\nb é\"c\\d");
    assert_ne!(compute_query_class(literal), common);
    let exact_bytes = "\"".repeat(MAX_RECALL_QUERY_ARRAY_BYTES);
    let cases = [
        (json!(["a", "b"]), r#"["a","b"]"#.into(), common.clone()),
        (json!(["b a"]), r#"["b a"]"#.into(), common.clone()),
        (json!("a b"), "a b".into(), common),
        (json!(literal), literal.into(), compute_query_class(literal)),
        (json!(escaped), escaped_json, escaped_class),
        (
            json!([&exact_bytes]),
            serde_json::to_string(&[&exact_bytes]).unwrap(),
            compute_query_class(&exact_bytes),
        ),
        (json!(""), "".into(), compute_query_class("")),
    ];
    for (index, (wire, raw, class)) in cases.into_iter().enumerate() {
        let served_at = 10_000 + index as i64;
        let receipt = pack
            .dispatch(
                "brain.record_serve",
                json!({
                    "consumer_kind": "recall",
                    "target_ids": [&target],
                    "ordered_targets": true,
                    "query_raw": wire,
                    "served_at": served_at,
                }),
                &registry,
                &token,
            )
            .await
            .unwrap();
        assert_eq!(
            receipt,
            json!({
                "ok": true, "written": 1, "skipped": 0,
                "query_class": class, "verb": "brain.record_serve",
            })
        );

        let sql = runtime.sql();
        let mut reader = sql.reader().await.unwrap();
        let row = reader
            .query_row(SqlStatement::new(
                "SELECT query_raw, query_class, rank FROM brain_serve_ledger WHERE target_id = ?1 AND served_at = ?2",
                vec![SqlValue::Text(target.clone()), SqlValue::Integer(served_at)],
            ))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.text("query_raw").unwrap(), raw);
        assert_eq!(row.text("query_class").unwrap(), class);
        assert_eq!(row.i64_or_none("rank"), Some(0));
        if wire.is_array() {
            assert_eq!(serde_json::from_str::<Value>(&raw).unwrap(), wire);
        }
    }
}

#[tokio::test]
async fn record_serve_validates_array_evidence_before_empty_receipt_or_write() {
    let (pack, runtime) = make_pack();
    let registry = empty_registry();
    let token = runtime.authorize(Namespace::local()).unwrap();
    let target = create_test_entity(&runtime, &token).await;
    let oversized = MAX_RECALL_QUERY_ARRAY_BYTES + 1;
    let invalid_queries = [
        json!([]),
        json!(["a", 1]),
        json!(["a", " \t"]),
        json!(["a".repeat(oversized)]),
        json!((0..=MAX_RECALL_QUERY_ARRAY_TERMS)
            .map(|index| index.to_string())
            .collect::<Vec<_>>()),
        Value::Null,
    ];
    for invalid in invalid_queries {
        for targets in [json!([]), json!([&target])] {
            let error = pack
                .dispatch(
                    "brain.record_serve",
                    json!({"consumer_kind": "recall", "target_ids": targets, "query_raw": invalid}),
                    &registry,
                    &token,
                )
                .await
                .unwrap_err();
            assert!(matches!(error, RuntimeError::InvalidInput(_)), "{error:?}");
        }
    }

    for query in [
        json!((0..MAX_RECALL_QUERY_ARRAY_TERMS)
            .map(|index| index.to_string())
            .collect::<Vec<_>>()),
        json!(""),
    ] {
        let receipt = pack
            .dispatch(
                "brain.record_serve",
                json!({"consumer_kind": "recall", "target_ids": [], "query_raw": query}),
                &registry,
                &token,
            )
            .await
            .unwrap();
        assert_eq!(
            receipt,
            json!({"ok": true, "written": 0, "skipped": 0, "verb": "brain.record_serve"})
        );
    }
    let count = runtime
        .sql()
        .reader()
        .await
        .unwrap()
        .count(SqlStatement::new(
            "SELECT COUNT(*) FROM brain_serve_ledger",
            vec![],
        ))
        .await
        .unwrap();
    assert_eq!(count, 0);
}
