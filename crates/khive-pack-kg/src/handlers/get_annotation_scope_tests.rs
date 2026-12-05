use khive_runtime::pack::PackRuntime;
use khive_runtime::{KhiveRuntime, Namespace, VerbRegistryBuilder};
use serde_json::json;

use crate::KgPack;

/// `get` on an edge lists its annotating notes. That list is a multi-record
/// read beside the record the caller named, so an annotating note outside the
/// caller's read scope is not in it. Controls: an in-scope note annotating the
/// same edge is listed, and a caller whose read scope holds the other
/// namespace receives both notes.
#[tokio::test]
async fn get_edge_lists_only_annotations_in_the_read_scope() {
    let rt = KhiveRuntime::memory().expect("in-memory runtime must succeed");
    let local = rt.authorize(Namespace::local()).expect("authorize local");
    let private_ns = Namespace::parse("private-n").expect("valid namespace");
    let private = rt.authorize(private_ns.clone()).expect("authorize private");
    let reader = rt
        .authorize_with_visibility(Namespace::local(), vec![private_ns])
        .expect("authorize reader");
    let mut builder = VerbRegistryBuilder::new();
    builder.register(KgPack::new(rt.clone()));
    let registry = builder.build().expect("registry build");
    let pack = KgPack::new(rt);
    let call = |token: &'static str, verb: &'static str, params: serde_json::Value| {
        let (pack, registry) = (&pack, &registry);
        let token = match token {
            "local" => &local,
            "reader" => &reader,
            _ => &private,
        };
        async move {
            pack.dispatch(verb, params, registry, token)
                .await
                .unwrap_or_else(|error| panic!("{verb}: {error}"))
        }
    };

    let source = call(
        "local",
        "create",
        json!({"kind": "entity", "name": "AnnotatedSource", "entity_kind": "concept"}),
    )
    .await;
    let target = call(
        "local",
        "create",
        json!({"kind": "entity", "name": "AnnotatedTarget", "entity_kind": "concept"}),
    )
    .await;
    let edge = call(
        "local",
        "link",
        json!({"source_id": source["id"], "target_id": target["id"], "relation": "supports"}),
    )
    .await;
    let edge_id = edge["id"].as_str().expect("edge id").to_string();
    let local_note = call(
        "local",
        "create",
        json!({"kind": "note", "content": "local annotation", "annotates": [edge_id]}),
    )
    .await;
    let private_note = call(
        "private",
        "create",
        json!({"kind": "note", "content": "private annotation", "annotates": [edge_id]}),
    )
    .await;

    let listed = call("local", "list", json!({"kind": "note"})).await;
    assert!(
        !listed.to_string().contains("private annotation"),
        "precondition: the note is outside the caller's read scope: {listed}"
    );

    let annotation_ids = |fetched: &serde_json::Value| {
        fetched["annotations"]
            .as_array()
            .expect("edge get lists annotations")
            .iter()
            .map(|note| note["id"].clone())
            .collect::<Vec<_>>()
    };
    let fetched = call("local", "get", json!({"id": edge_id})).await;
    let ids = annotation_ids(&fetched);
    assert!(ids.contains(&local_note["id"]), "control: {fetched}");
    assert!(
        !ids.contains(&private_note["id"]),
        "an annotation outside the read scope is listed: {fetched}"
    );
    assert!(
        !fetched.to_string().contains("private annotation"),
        "an annotation body outside the read scope is returned: {fetched}"
    );

    let fetched = call("reader", "get", json!({"id": edge_id})).await;
    let ids = annotation_ids(&fetched);
    assert!(
        ids.contains(&local_note["id"]) && ids.contains(&private_note["id"]),
        "control, a caller whose read scope holds private-n: {fetched}"
    );
}
