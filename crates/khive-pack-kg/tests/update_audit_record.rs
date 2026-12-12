//! The audit row of a successful `update` names the kind of the record it
//! updated and the byte length of the record's text, beside the usage units and
//! never inside them; a failed or refused update's row names nothing.

use khive_pack_kg::KgPack;
use khive_runtime::usage::{scope, UsageContext};
use khive_runtime::{KhiveRuntime, VerbRegistry, VerbRegistryBuilder};
use serde_json::{json, Value};

/// The closed counter set of the usage object (ADR-103 Amendment 2, Part 1).
const COUNTERS: [&str; 7] = [
    "embed_calls",
    "fts_passes",
    "vector_passes",
    "graph_hops",
    "db_round_trips",
    "ann_jobs_consumed",
    "event_rows",
];

fn registry() -> VerbRegistry {
    let runtime = KhiveRuntime::memory().expect("in-memory runtime");
    let mut builder = VerbRegistryBuilder::new();
    builder
        .with_runtime_event_store(&runtime)
        .expect("runtime audit store");
    builder.register(KgPack::new(runtime));
    builder.build().expect("registry")
}

/// The dispatch audit rows of `update`; the note's own `note_updated` event
/// shares the verb and is left out.
async fn update_rows(registry: &VerbRegistry) -> Vec<Value> {
    let events = registry
        .dispatch(
            "list",
            json!({"kind": "event", "verb": "update", "limit": 50}),
        )
        .await
        .expect("list the update audit rows");
    events["items"]
        .as_array()
        .expect("items")
        .iter()
        .filter(|row| row["kind"] == "audit")
        .cloned()
        .collect()
}

/// Create one record, update it inside an armed usage context, and return the
/// usage the response would carry with the update's one audit row.
async fn update_once(create: Value, update: impl Fn(&str) -> Value) -> (Value, Value) {
    let registry = registry();
    let created = registry.dispatch("create", create).await.expect("create");
    let id = created["id"].as_str().expect("created id").to_owned();
    let ctx = UsageContext::new();
    scope(ctx.clone(), registry.dispatch("update", update(&id)))
        .await
        .expect("update");
    let usage = ctx.shipping_snapshot().expect("measured usage");
    let rows = update_rows(&registry).await;
    assert_eq!(rows.len(), 1, "one update, one audit row: {rows:?}");
    (usage, rows[0].clone())
}

#[tokio::test]
async fn an_update_row_names_the_record_beside_the_unchanged_units() {
    // "naïve" is 6 bytes and 5 characters, so a character count fails here.
    let note = update_once(
        json!({"kind": "note", "note_kind": "observation", "name": "Measured", "content": "first text"}),
        |id| json!({"id": id, "kind": "note", "content": "second text, naïve"}),
    )
    .await;
    let entity = update_once(
        json!({"kind": "concept", "name": "Recorded concept", "description": "first description"}),
        |id| json!({"id": id, "kind": "entity", "description": "a second description"}),
    )
    .await;

    for ((usage, row), kind, text_bytes) in [
        (
            note,
            "observation",
            "Measured".len() + "second text, naïve".len(),
        ),
        (
            entity,
            "concept",
            "Recorded concept".len() + "a second description".len(),
        ),
    ] {
        assert_eq!(
            row.pointer("/payload/resource/record"),
            Some(&json!({"kind": kind, "text_bytes": text_bytes, "properties_bytes": 0})),
            "the record object names the kind, the text size and the properties size only: {row}"
        );
        let units = row
            .pointer("/payload/resource/units")
            .expect("the row carries the usage units");
        assert_eq!(
            &usage, units,
            "the response's usage and the row's units are the same object: {row}"
        );
        let keys = usage.as_object().expect("usage is an object");
        assert!(
            keys.keys().all(|key| COUNTERS.contains(&key.as_str())),
            "usage holds only the closed counters: {usage}"
        );
    }
    assert_eq!("naïve".len(), 6);
}

#[tokio::test]
async fn a_failed_or_refused_update_row_names_no_record() {
    let registry = registry();
    let created = registry
        .dispatch(
            "create",
            json!({"kind": "note", "note_kind": "observation", "content": "kept text"}),
        )
        .await
        .expect("create");
    let id = created["id"].as_str().expect("created id").to_owned();

    registry
        .dispatch(
            "update",
            json!({"id": "00000000-0000-4000-8000-000000000001", "kind": "note", "content": "x"}),
        )
        .await
        .expect_err("an update of a missing note fails");
    registry
        .dispatch(
            "update",
            json!({"id": id, "kind": "insight", "content": "refused text"}),
        )
        .await
        .expect_err("an update naming the wrong kind is refused");

    let rows = update_rows(&registry).await;
    assert_eq!(rows.len(), 2, "both updates wrote an audit row: {rows:?}");
    for row in &rows {
        assert!(
            row.pointer("/payload/resource").is_some(),
            "the row is a dispatch audit row: {row}"
        );
        assert_eq!(
            row.pointer("/payload/resource/record"),
            None,
            "a failed or refused update names no record: {row}"
        );
    }

    // Control in the same store: a successful update is read with its record.
    registry
        .dispatch(
            "update",
            json!({"id": id, "kind": "note", "content": "accepted text"}),
        )
        .await
        .expect("update");
    let named = update_rows(&registry)
        .await
        .into_iter()
        .filter(|row| row.pointer("/payload/resource/record").is_some())
        .count();
    assert_eq!(named, 1, "the successful update's row names its record");
}
