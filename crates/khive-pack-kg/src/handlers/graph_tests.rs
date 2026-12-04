use khive_runtime::pack::PackRuntime;
use khive_runtime::{KhiveRuntime, Namespace, VerbRegistryBuilder};
use khive_types::EdgeRelation;
use serde_json::json;

use super::*;

async fn pooled_reader_checkouts(runtime: &KhiveRuntime) -> u64 {
    runtime
        .db_diagnostics()
        .await
        .expect("reader diagnostics")
        .reader_contention
        .pooled_reader_checkouts
}

/// Regression for #1670: `neighbors` response must carry the edge's
/// stored `source_id`/`target_id`, independent of `direction` and
/// `origin_id` (which always echoes the queried node). Without the
/// `graph.rs` fix, `NeighborHitResponse` serializes only `origin_id` +
/// the flattened `NeighborHit` — `source_id`/`target_id` are absent.
#[tokio::test]
async fn neighbors_stored_direction() {
    let rt = KhiveRuntime::memory().expect("in-memory runtime must succeed");
    let token = rt.authorize(Namespace::local()).expect("authorize");
    let mut builder = VerbRegistryBuilder::new();
    builder.register(KgPack::new(rt.clone()));
    let registry = builder.build().expect("registry build");
    let pack = KgPack::new(rt);

    let src = pack
        .dispatch(
            "create",
            json!({"kind": "entity", "name": "Src1670", "entity_kind": "concept"}),
            &registry,
            &token,
        )
        .await
        .expect("create source must succeed");
    let tgt = pack
        .dispatch(
            "create",
            json!({"kind": "entity", "name": "Tgt1670", "entity_kind": "concept"}),
            &registry,
            &token,
        )
        .await
        .expect("create target must succeed");
    let src_id = src["id"].as_str().expect("src id").to_string();
    let tgt_id = tgt["id"].as_str().expect("tgt id").to_string();

    pack.dispatch(
        "link",
        json!({"source_id": src_id, "target_id": tgt_id, "relation": "contains", "weight": 1.0}),
        &registry,
        &token,
    )
    .await
    .expect("link must succeed");

    // Querying from src with direction=out: origin_id == src. The
    // stored edge direction is unaffected by the query direction.
    let out = pack
        .dispatch(
            "neighbors",
            json!({"id": src_id, "direction": "out"}),
            &registry,
            &token,
        )
        .await
        .expect("neighbors out must succeed");
    let out_arr = out.as_array().expect("neighbors out returns array");
    let out_hit = out_arr
        .iter()
        .find(|h| h.get("id").and_then(Value::as_str) == Some(tgt_id.as_str()))
        .expect("must find tgt in outbound neighbors");
    assert_eq!(
        out_hit.get("source_id").and_then(Value::as_str),
        Some(src_id.as_str()),
        "source_id must be the edge's stored source; hit={out_hit}"
    );
    assert_eq!(
        out_hit.get("target_id").and_then(Value::as_str),
        Some(tgt_id.as_str()),
        "target_id must be the edge's stored target; hit={out_hit}"
    );
    assert_eq!(
        out_hit.get("origin_id").and_then(Value::as_str),
        Some(src_id.as_str()),
        "origin_id must echo the queried node"
    );

    // Querying from tgt with direction=in: origin_id == tgt, but the
    // stored edge direction (source == src, target == tgt) must not flip.
    let incoming = pack
        .dispatch(
            "neighbors",
            json!({"id": tgt_id, "direction": "in"}),
            &registry,
            &token,
        )
        .await
        .expect("neighbors in must succeed");
    let in_arr = incoming.as_array().expect("neighbors in returns array");
    let in_hit = in_arr
        .iter()
        .find(|h| h.get("id").and_then(Value::as_str) == Some(src_id.as_str()))
        .expect("must find src in inbound neighbors");
    assert_eq!(
        in_hit.get("source_id").and_then(Value::as_str),
        Some(src_id.as_str()),
        "source_id must be the edge's stored source regardless of query direction; hit={in_hit}"
    );
    assert_eq!(
        in_hit.get("target_id").and_then(Value::as_str),
        Some(tgt_id.as_str()),
        "target_id must be the edge's stored target regardless of query direction; hit={in_hit}"
    );
    assert_eq!(
        in_hit.get("origin_id").and_then(Value::as_str),
        Some(tgt_id.as_str()),
        "origin_id must echo the queried node, not the stored source"
    );

    // Omitted direction defaults to `both`, which the storage layer serves
    // through separate UNION ALL SQL rather than the single-direction
    // query, so it needs its own coverage: the stored endpoints must be
    // identical whichever side of the edge the query originates from.
    for (queried, expected_neighbor) in [(&src_id, &tgt_id), (&tgt_id, &src_id)] {
        let both = pack
            .dispatch("neighbors", json!({"id": queried}), &registry, &token)
            .await
            .expect("neighbors with omitted direction must succeed");
        let both_arr = both.as_array().expect("neighbors both returns array");
        let hit = both_arr
            .iter()
            .find(|h| h.get("id").and_then(Value::as_str) == Some(expected_neighbor.as_str()))
            .expect("must find the opposite endpoint under default direction");
        assert_eq!(
            hit.get("source_id").and_then(Value::as_str),
            Some(src_id.as_str()),
            "default-direction hit must carry the stored source; queried={queried} hit={hit}"
        );
        assert_eq!(
            hit.get("target_id").and_then(Value::as_str),
            Some(tgt_id.as_str()),
            "default-direction hit must carry the stored target; queried={queried} hit={hit}"
        );
        assert_eq!(
            hit.get("origin_id").and_then(Value::as_str),
            Some(queried.as_str()),
            "origin_id must echo the queried node under default direction"
        );
    }
}

/// Pins the encoding for an edge that could not be read back.
///
/// The neighbor query and the per-hit edge read are two separate reads, so
/// an edge deleted between them leaves the endpoints unknown. Reporting a
/// pair of nil UUIDs there would be a value-shaped absence: syntactically a
/// direction, semantically false, and indistinguishable from a real edge
/// between nil nodes. Since the entire purpose of these fields is to convey
/// the STORED direction, an unknown direction has to stay distinguishable
/// from a known one.
///
/// This asserts the wire format rather than the race: it fails if the
/// unknown case is ever encoded as `Uuid::nil()` again.
#[test]
fn unresolvable_edge_endpoints_serialize_as_null_never_nil_uuids() {
    let response = NeighborHitResponse {
        origin_id: Uuid::from_u128(1),
        source_id: None,
        target_id: None,
        hit: NeighborHit {
            node_id: Uuid::from_u128(2),
            edge_id: Uuid::from_u128(3),
            relation: EdgeRelation::Contains,
            weight: 1.0,
            name: None,
            kind: None,
            entity_type: None,
        },
    };

    let encoded = serde_json::to_value(&response).expect("serialize");
    assert_eq!(
        encoded.get("source_id"),
        Some(&Value::Null),
        "an unreadable edge must report a null source_id; encoded={encoded}"
    );
    assert_eq!(
        encoded.get("target_id"),
        Some(&Value::Null),
        "an unreadable edge must report a null target_id; encoded={encoded}"
    );

    let nil = Uuid::nil().to_string();
    assert_ne!(
        encoded.get("source_id").and_then(Value::as_str),
        Some(nil.as_str()),
        "the unknown case must not be encoded as the nil UUID: a consumer \
             cannot tell that apart from a stored direction"
    );

    // Control: a KNOWN direction still serializes as the plain id, so the
    // assertions above are about the unknown case and not about the field
    // disappearing from the response altogether.
    let known = NeighborHitResponse {
        source_id: Some(Uuid::from_u128(7)),
        target_id: Some(Uuid::from_u128(8)),
        ..response
    };
    let encoded = serde_json::to_value(&known).expect("serialize");
    assert_eq!(
        encoded.get("source_id").and_then(Value::as_str),
        Some(Uuid::from_u128(7).to_string().as_str()),
        "a known source must still serialize as its id; encoded={encoded}"
    );
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn neighbors_limit_cursor_kind_and_projection_contract() {
    let rt = KhiveRuntime::memory().expect("in-memory runtime must succeed");
    let token = rt.authorize(Namespace::local()).expect("authorize");
    let mut builder = VerbRegistryBuilder::new();
    builder.register(KgPack::new(rt.clone()));
    let registry = builder.build().expect("registry build");
    let pack = KgPack::new(rt.clone());

    let root = pack
        .dispatch(
            "create",
            json!({"kind": "entity", "name": "Root2674", "entity_kind": "concept"}),
            &registry,
            &token,
        )
        .await
        .expect("create root must succeed");
    let root_id = root["id"].as_str().expect("root id").to_string();

    for index in 0..5 {
        let target = pack
            .dispatch(
                "create",
                json!({
                    "kind": "entity",
                    "name": format!("Neighbor2674-{index}"),
                    "entity_kind": "concept"
                }),
                &registry,
                &token,
            )
            .await
            .expect("create target must succeed");
        pack.dispatch(
            "link",
            json!({
                "source_id": root_id,
                "target_id": target["id"],
                "relation": "supports",
                "weight": 1.0
            }),
            &registry,
            &token,
        )
        .await
        .expect("link target must succeed");
    }

    let note = pack
        .dispatch(
            "create",
            json!({
                "kind": "note",
                "note_kind": "observation",
                "content": "Neighbor observation 2674"
            }),
            &registry,
            &token,
        )
        .await
        .expect("create note must succeed");
    pack.dispatch(
        "link",
        json!({
            "source_id": note["id"],
            "target_id": root_id,
            "relation": "annotates",
            "weight": 1.0
        }),
        &registry,
        &token,
    )
    .await
    .expect("link note must succeed");

    let control = pack
        .dispatch(
            "neighbors",
            json!({"id": root_id, "direction": "both"}),
            &registry,
            &token,
        )
        .await
        .expect("control neighbors must succeed");
    let control_ids: Vec<&str> = control
        .as_array()
        .expect("no-limit neighbors remain an array")
        .iter()
        .map(|hit| hit["id"].as_str().expect("control neighbor id"))
        .collect();
    assert_eq!(control_ids.len(), 6);

    let mut page = pack
        .dispatch(
            "neighbors",
            json!({"id": root_id, "direction": "both", "limit": 2}),
            &registry,
            &token,
        )
        .await
        .expect("first neighbor page must succeed");
    assert_eq!(page["requested_limit"], 2);
    assert_eq!(page["effective_limit"], 2);
    assert_eq!(page["limit_clamped"], false);
    let mut paged_ids = Vec::new();
    loop {
        let page_items = page["neighbors"].as_array().expect("neighbor page array");
        assert!(page_items.len() <= 2);
        paged_ids.extend(
            page_items
                .iter()
                .map(|hit| hit["id"].as_str().expect("paged neighbor id").to_string()),
        );
        let Some(after) = page["next_after"].as_str().map(str::to_owned) else {
            break;
        };
        page = pack
            .dispatch(
                "neighbors",
                json!({
                    "id": root_id,
                    "direction": "both",
                    "limit": 2,
                    "after": after
                }),
                &registry,
                &token,
            )
            .await
            .expect("continuation neighbor page must succeed");
    }
    assert_eq!(paged_ids, control_ids);

    let over_cap = pack
        .dispatch(
            "neighbors",
            json!({"id": root_id, "direction": "both", "limit": 2001}),
            &registry,
            &token,
        )
        .await
        .expect("over-cap neighbors must succeed");
    assert_eq!(over_cap["neighbors"].as_array().unwrap().len(), 6);
    assert_eq!(over_cap["requested_limit"], 2001);
    assert_eq!(over_cap["effective_limit"], 1000);
    assert_eq!(over_cap["limit_clamped"], true);

    let filtered = pack
        .dispatch(
            "neighbors",
            json!({"id": root_id, "direction": "both", "neighbor_kinds": ["observation"]}),
            &registry,
            &token,
        )
        .await
        .expect("kind-filtered neighbors must succeed");
    assert_eq!(filtered.as_array().unwrap().len(), 1);
    assert_eq!(filtered[0]["kind"], "observation");

    let edge_projection = pack
        .dispatch(
            "neighbors",
            json!({"id": root_id, "direction": "out", "limit": 1, "projection": "edge"}),
            &registry,
            &token,
        )
        .await
        .expect("edge projection must succeed");
    assert!(edge_projection["neighbors"][0].get("source_id").is_some());
    assert!(edge_projection["neighbors"][0].get("target_id").is_some());
    assert!(edge_projection["neighbors"][0].get("id").is_none());

    let summary_projection = pack
        .dispatch(
            "neighbors",
            json!({"id": root_id, "direction": "out", "limit": 1, "projection": "summary"}),
            &registry,
            &token,
        )
        .await
        .expect("summary projection must succeed");
    assert!(summary_projection["neighbors"][0].get("id").is_some());
    assert!(summary_projection["neighbors"][0].get("name").is_some());
    assert!(summary_projection["neighbors"][0]
        .get("source_id")
        .is_none());

    let record_projection = pack
        .dispatch(
            "neighbors",
            json!({"id": root_id, "direction": "out", "limit": 1, "projection": "record"}),
            &registry,
            &token,
        )
        .await
        .expect("record projection must succeed");
    let record_hit = &record_projection["neighbors"][0];
    let expected_summary = json!({
        "neighbors": [{
            "origin_id": record_hit["origin_id"],
            "id": record_hit["id"],
            "edge_id": record_hit["edge_id"],
            "relation": record_hit["relation"],
            "weight": record_hit["weight"],
            "name": record_hit["name"],
            "kind": record_hit["kind"],
            "entity_type": record_hit["entity_type"],
        }],
        "next_after": record_projection["next_after"],
        "requested_limit": 1,
        "effective_limit": 1,
        "limit_clamped": false,
    });
    assert_eq!(
        serde_json::to_vec(&summary_projection).expect("serialize summary"),
        serde_json::to_vec(&expected_summary).expect("serialize expected summary"),
        "Summary must keep its existing wire response"
    );

    // The pool counter measures the actual reader calls behind the handler.
    // Both projections run the same adjacency query; only Record needs the
    // additional batched endpoint read. Account for diagnostics' own fixed
    // read cost by measuring one pair of empty snapshots first.
    let diagnostics_before = pooled_reader_checkouts(&rt).await;
    let diagnostics_after = pooled_reader_checkouts(&rt).await;
    let diagnostics_cost = diagnostics_after - diagnostics_before;
    let before_query = pooled_reader_checkouts(&rt).await;
    let query_hits = rt
        .neighbors_with_query_page(
            &token,
            root_id.parse().expect("root UUID"),
            NeighborQuery {
                direction: parse_direction(Some("out")).expect("direction"),
                relations: None,
                limit: Some(4),
                min_weight: None,
            },
            None,
            None,
            true,
        )
        .await
        .expect("adjacency query");
    let query_cost = pooled_reader_checkouts(&rt).await - before_query;
    assert_eq!(query_hits.len(), 4, "three hits plus a pagination probe");

    let before_summary = pooled_reader_checkouts(&rt).await;
    let summary = pack
        .dispatch(
            "neighbors",
            json!({"id": root_id, "direction": "out", "limit": 3, "projection": "summary"}),
            &registry,
            &token,
        )
        .await
        .expect("summary projection");
    let summary_cost = pooled_reader_checkouts(&rt).await - before_summary;
    assert_eq!(summary["neighbors"].as_array().unwrap().len(), 3);
    assert_eq!(
        summary_cost, query_cost,
        "Summary must perform zero extra edge reads"
    );

    let before_edge = pooled_reader_checkouts(&rt).await;
    rt.get_edge(&token, query_hits[0].edge_id)
        .await
        .expect("edge read")
        .expect("existing edge");
    let edge_cost = pooled_reader_checkouts(&rt).await - before_edge - diagnostics_cost;
    assert!(edge_cost > 0, "edge read must be visible in pool counters");

    let before_record = pooled_reader_checkouts(&rt).await;
    let record = pack
        .dispatch(
            "neighbors",
            json!({"id": root_id, "direction": "out", "limit": 3, "projection": "record"}),
            &registry,
            &token,
        )
        .await
        .expect("record projection");
    let record_cost = pooled_reader_checkouts(&rt).await - before_record;
    assert_eq!(record["neighbors"].as_array().unwrap().len(), 3);
    assert_eq!(
        record_cost,
        query_cost + edge_cost,
        "Record must batch the retained edge IDs into one namespace window"
    );

    let context_over_cap = pack
        .dispatch(
            "context",
            json!({"entity_ids": [root_id], "hops": 0, "limit": 21}),
            &registry,
            &token,
        )
        .await
        .expect("over-cap context must succeed");
    assert_eq!(context_over_cap["requested_limit"], 21);
    assert_eq!(context_over_cap["effective_limit"], 20);
    assert_eq!(context_over_cap["limit_clamped"], true);

    let context_under_cap = pack
        .dispatch(
            "context",
            json!({"entity_ids": [root_id], "hops": 0, "limit": 3}),
            &registry,
            &token,
        )
        .await
        .expect("under-cap context must succeed");
    assert_eq!(context_under_cap["requested_limit"], 3);
    assert_eq!(context_under_cap["effective_limit"], 3);
    assert_eq!(context_under_cap["limit_clamped"], false);
}

/// The full projection carries what the record projection leaves out: the neighbor's
/// properties and description and the edge's metadata, each null where there is none.
#[tokio::test]
async fn neighbors_full_projection_carries_properties_and_edge_metadata() {
    let rt = KhiveRuntime::memory().expect("in-memory runtime must succeed");
    let token = rt.authorize(Namespace::local()).expect("authorize");
    let mut builder = VerbRegistryBuilder::new();
    builder.register(KgPack::new(rt.clone()));
    let registry = builder.build().expect("registry build");
    let pack = KgPack::new(rt);
    let call = |verb: &'static str, params: serde_json::Value| {
        let (pack, registry, token) = (&pack, &registry, &token);
        async move {
            pack.dispatch(verb, params, registry, token)
                .await
                .unwrap_or_else(|error| panic!("{verb}: {error}"))
        }
    };

    let root = call(
        "create",
        json!({"kind": "entity", "name": "FullRoot", "entity_kind": "concept"}),
    )
    .await;
    let described = call(
        "create",
        json!({"kind": "entity", "name": "FullDescribed", "entity_kind": "concept",
            "description": "A neighbor with a body.", "properties": {"domain": "retrieval", "rank": 2}}),
    )
    .await;
    let bare = call(
        "create",
        json!({"kind": "entity", "name": "FullBare", "entity_kind": "concept"}),
    )
    .await;
    let note = call(
        "create",
        json!({"kind": "note", "note_kind": "observation", "content": "Full observation",
            "properties": {"source": "bench"}}),
    )
    .await;
    let root_id = root["id"].as_str().expect("root id").to_owned();
    call(
        "link",
        json!({"source_id": root_id, "target_id": described["id"], "relation": "supports",
            "weight": 0.8, "metadata": {"reason": "measured", "run": 7}}),
    )
    .await;
    call(
        "link",
        json!({"source_id": root_id, "target_id": bare["id"], "relation": "supports", "weight": 0.5}),
    )
    .await;
    call(
        "link",
        json!({"source_id": note["id"], "target_id": root_id, "relation": "annotates", "weight": 1.0}),
    )
    .await;

    let full = call(
        "neighbors",
        json!({"id": root_id, "direction": "both", "limit": 10, "projection": "full"}),
    )
    .await;
    let hits = full["neighbors"].as_array().expect("full is a page");
    assert_eq!(hits.len(), 3, "{full}");
    let hit = |id: &serde_json::Value| {
        hits.iter()
            .find(|hit| hit["id"] == *id)
            .unwrap_or_else(|| panic!("neighbor {id} in {full}"))
    };

    let described_hit = hit(&described["id"]);
    assert_eq!(
        described_hit["properties"],
        json!({"domain": "retrieval", "rank": 2})
    );
    assert_eq!(described_hit["description"], "A neighbor with a body.");
    assert_eq!(
        described_hit["edge_metadata"],
        json!({"reason": "measured", "run": 7})
    );
    // The record fields are all still there.
    assert_eq!(described_hit["name"], "FullDescribed");
    assert_eq!(described_hit["source_id"], json!(root_id));
    assert_eq!(described_hit["target_id"], described["id"]);

    let bare_hit = hit(&bare["id"]);
    assert_eq!(
        bare_hit["properties"],
        serde_json::Value::Null,
        "{bare_hit}"
    );
    assert_eq!(bare_hit["description"], serde_json::Value::Null);
    assert_eq!(bare_hit["edge_metadata"], serde_json::Value::Null);

    let note_hit = hit(&note["id"]);
    assert_eq!(note_hit["properties"]["source"], "bench", "{note_hit}");
    assert_eq!(note_hit["description"], serde_json::Value::Null);
    assert_eq!(note_hit["source_id"], note["id"]);

    // The record projection keeps its shape: none of the three fields.
    let record = call(
        "neighbors",
        json!({"id": root_id, "direction": "both", "limit": 10, "projection": "record"}),
    )
    .await;
    for hit in record["neighbors"].as_array().expect("record page") {
        for key in ["properties", "description", "content", "edge_metadata"] {
            assert!(hit.get(key).is_none(), "record carries {key}: {hit}");
        }
    }
}

/// The full projection carries a note neighbor's content and properties as `get` returns
/// them, an entity neighbor's content is null, and a page of one continues by cursor.
#[tokio::test]
async fn neighbors_full_projection_carries_note_content_as_get_returns_it() {
    let rt = KhiveRuntime::memory().expect("in-memory runtime must succeed");
    let token = rt.authorize(Namespace::local()).expect("authorize");
    let mut builder = VerbRegistryBuilder::new();
    builder.register(KgPack::new(rt.clone()));
    let registry = builder.build().expect("registry build");
    let pack = KgPack::new(rt);
    let call = |verb: &'static str, params: serde_json::Value| {
        let (pack, registry, token) = (&pack, &registry, &token);
        async move {
            pack.dispatch(verb, params, registry, token)
                .await
                .unwrap_or_else(|error| panic!("{verb}: {error}"))
        }
    };

    let anchor = call(
        "create",
        json!({"kind": "entity", "name": "ContentAnchor", "entity_kind": "concept"}),
    )
    .await;
    let anchor_id = anchor["id"].as_str().expect("anchor id").to_owned();
    let mut notes = Vec::new();
    for (content, source) in [
        ("First observation\nwith a second line.", "run 1"),
        ("Second observation.", "run 2"),
    ] {
        let note = call(
            "create",
            json!({"kind": "note", "note_kind": "observation", "content": content,
                "properties": {"source": source}}),
        )
        .await;
        call(
            "link",
            json!({"source_id": note["id"], "target_id": anchor_id, "relation": "annotates", "weight": 1.0}),
        )
        .await;
        notes.push(note["id"].clone());
    }
    let entity = call(
        "create",
        json!({"kind": "entity", "name": "ContentEntity", "entity_kind": "concept"}),
    )
    .await;
    call(
        "link",
        json!({"source_id": anchor_id, "target_id": entity["id"], "relation": "supports", "weight": 0.5}),
    )
    .await;

    let full = call(
        "neighbors",
        json!({"id": anchor_id, "limit": 10, "projection": "full"}),
    )
    .await;
    let hits = full["neighbors"].as_array().expect("full is a page");
    assert_eq!(hits.len(), 3, "{full}");
    for id in &notes {
        let got = call("get", json!({"id": id})).await;
        let hit = hits
            .iter()
            .find(|hit| hit["id"] == *id)
            .unwrap_or_else(|| panic!("note {id} in {full}"));
        assert_eq!(hit["content"], got["content"], "{hit} against {got}");
        assert_eq!(hit["properties"], got["properties"], "{hit} against {got}");
        assert_eq!(
            hit["properties"]["source"], got["properties"]["source"],
            "{hit}"
        );
    }
    let entity_hit = hits
        .iter()
        .find(|hit| hit["id"] == entity["id"])
        .expect("entity neighbor");
    assert_eq!(
        entity_hit["content"],
        serde_json::Value::Null,
        "{entity_hit}"
    );

    // A page of one stays one hit and carries the cursor; the rest arrive by it, each
    // with its content, and no neighbor repeats.
    let mut seen = Vec::new();
    let mut after = String::new();
    loop {
        let page = call(
            "neighbors",
            json!({"id": anchor_id, "limit": 1, "after": after, "projection": "full"}),
        )
        .await;
        let items = page["neighbors"].as_array().expect("page");
        assert!(items.len() <= 1, "{page}");
        for item in items {
            if notes.contains(&item["id"]) {
                assert!(item["content"].is_string(), "{item}");
            }
            assert!(!seen.contains(&item["id"]), "repeated neighbor: {page}");
            seen.push(item["id"].clone());
        }
        match page["next_after"].as_str() {
            Some(next) => after = next.to_owned(),
            None => break,
        }
        assert!(seen.len() <= 3, "the cursor walk does not end: {page}");
    }
    assert_eq!(seen.len(), 3, "every neighbor arrives once by cursor");
}

/// A neighbor or path record outside the caller's read scope is not returned,
/// even when the edge reaching it is in scope (ADR-007, neighbors and
/// traverse qualification, point 2). Controls: an in-scope neighbor on the
/// same anchor is returned, and a caller whose read scope holds the other
/// namespace receives its records.
#[tokio::test]
async fn neighbors_omit_records_outside_the_read_scope() {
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

    let anchor = call(
        "local",
        "create",
        json!({"kind": "entity", "name": "ScopeAnchor", "entity_kind": "concept"}),
    )
    .await;
    let anchor_id = anchor["id"].clone();
    let in_scope = call(
        "local",
        "create",
        json!({"kind": "entity", "name": "InScope", "entity_kind": "concept"}),
    )
    .await;
    let private_note = call(
        "private",
        "create",
        json!({"kind": "note", "note_kind": "observation", "name": "PrivateNote",
            "content": "private body"}),
    )
    .await;
    let private_entity = call(
        "private",
        "create",
        json!({"kind": "entity", "name": "PrivateEntity", "entity_kind": "concept"}),
    )
    .await;
    for target in [&in_scope["id"], &private_entity["id"]] {
        call(
            "local",
            "link",
            json!({"source_id": anchor_id, "target_id": target, "relation": "supports", "weight": 1.0}),
        )
        .await;
    }
    call(
        "local",
        "link",
        json!({"source_id": private_note["id"], "target_id": anchor_id, "relation": "annotates", "weight": 1.0}),
    )
    .await;

    let listed = call("local", "list", json!({"kind": "note"})).await;
    assert!(
        !listed.to_string().contains("PrivateNote"),
        "precondition: the note is outside the caller's read scope: {listed}"
    );

    let private_ids = [private_note["id"].clone(), private_entity["id"].clone()];
    let mut returned = Vec::new();
    // `id` names the neighbor in the record projections; the edge
    // projection names it as an endpoint.
    let endpoints = |hit: &serde_json::Value| {
        [&hit["id"], &hit["source_id"], &hit["target_id"]]
            .into_iter()
            .cloned()
            .collect::<Vec<_>>()
    };
    for projection in ["record", "summary", "full", "edge"] {
        for (caller, expect_private) in [("local", false), ("reader", true)] {
            let page = call(
                caller,
                "neighbors",
                json!({"id": anchor_id, "limit": 10, "projection": projection}),
            )
            .await;
            let hits = page["neighbors"].as_array().expect("page");
            let named: Vec<serde_json::Value> = hits.iter().flat_map(endpoints).collect();
            assert!(
                named.contains(&in_scope["id"]),
                "control, {caller} {projection}: {page}"
            );
            for id in &private_ids {
                if named.contains(id) != expect_private {
                    returned.push(format!("{caller} {projection}: {page}"));
                }
            }
        }
    }
    // The context verb reads the same adjacency.
    for (caller, expect_private) in [("local", false), ("reader", true)] {
        let context = call(
            caller,
            "context",
            json!({"entity_ids": [anchor_id], "hops": 1, "direction": "both"}),
        )
        .await;
        let text = context.to_string();
        assert!(
            text.contains(in_scope["id"].as_str().expect("id")),
            "control, {caller} context: {context}"
        );
        for id in &private_ids {
            if text.contains(id.as_str().expect("id")) != expect_private {
                returned.push(format!("{caller} context: {context}"));
            }
        }
    }
    for (caller, expect_private) in [("local", false), ("reader", true)] {
        let paths = call(
            caller,
            "traverse",
            json!({"roots": [anchor_id], "max_depth": 1, "direction": "both"}),
        )
        .await;
        let nodes: Vec<serde_json::Value> = paths
            .as_array()
            .expect("paths")
            .iter()
            .flat_map(|path| path["nodes"].as_array().expect("nodes").clone())
            .map(|node| node["id"].clone())
            .collect();
        assert!(
            nodes.contains(&in_scope["id"]),
            "control, {caller} traverse: {paths}"
        );
        for id in &private_ids {
            if nodes.contains(id) != expect_private {
                returned.push(format!("{caller} traverse: {paths}"));
            }
        }
    }
    assert!(
        returned.is_empty(),
        "read scope not applied (local must not see private-n, reader must):\n{}",
        returned.join("\n")
    );
}

/// A neighbors page that drops records ranked ahead of the caller's
/// neighbors (outside the read scope, or deleted) still fills to its limit
/// and hands a cursor while more rows remain, so a caller walking pages
/// reaches every neighbor it may read.
#[tokio::test]
async fn neighbors_pages_fill_past_dropped_records() {
    let rt = KhiveRuntime::memory().expect("in-memory runtime must succeed");
    let local = rt.authorize(Namespace::local()).expect("authorize local");
    let private = rt
        .authorize(Namespace::parse("private-n").expect("valid namespace"))
        .expect("authorize private");
    let mut builder = VerbRegistryBuilder::new();
    builder.register(KgPack::new(rt.clone()));
    let registry = builder.build().expect("registry build");
    let pack = KgPack::new(rt);
    let call = |private_caller: bool, verb: &'static str, params: serde_json::Value| {
        let (pack, registry) = (&pack, &registry);
        let token = if private_caller { &private } else { &local };
        async move {
            pack.dispatch(verb, params, registry, token)
                .await
                .unwrap_or_else(|error| panic!("{verb}: {error}"))
        }
    };
    let entity = |private_caller: bool, name: String| {
        let call = &call;
        async move {
            call(
                private_caller,
                "create",
                json!({"kind": "entity", "name": name, "entity_kind": "concept"}),
            )
            .await["id"]
                .clone()
        }
    };

    for case in ["outside the read scope", "deleted"] {
        let anchor = entity(false, format!("PageAnchor {case}")).await;
        let mut dropped = Vec::new();
        for index in 0..3 {
            dropped.push(entity(case != "deleted", format!("Dropped {case} {index}")).await);
        }
        let mut readable = Vec::new();
        for index in 0..3 {
            readable.push(entity(false, format!("Readable {case} {index}")).await);
        }
        for (targets, weight) in [(&dropped, 0.9), (&readable, 0.5)] {
            for target in targets {
                call(
                    false,
                    "link",
                    json!({"source_id": anchor, "target_id": target, "relation": "supports", "weight": weight}),
                )
                .await;
            }
        }
        if case == "deleted" {
            for target in &dropped {
                call(false, "delete", json!({"id": target})).await;
            }
        }

        let mut seen = Vec::new();
        let mut after: Option<String> = None;
        let mut page_sizes = Vec::new();
        for _ in 0..4 {
            let mut params = json!({"id": anchor, "limit": 2, "projection": "summary"});
            if let Some(cursor) = &after {
                params["after"] = json!(cursor);
            }
            let page = call(false, "neighbors", params).await;
            let hits = page["neighbors"].as_array().expect("page");
            page_sizes.push(hits.len());
            seen.extend(hits.iter().map(|hit| hit["id"].clone()));
            match page["next_after"].as_str() {
                Some(cursor) => after = Some(cursor.to_string()),
                None => break,
            }
        }
        assert_eq!(page_sizes, vec![2, 1], "{case}: page sizes");
        seen.sort_by_key(|id| id.to_string());
        readable.sort_by_key(|id| id.to_string());
        assert_eq!(seen, readable, "{case}: every readable neighbor once");
    }
}

/// A neighbors page whose scan reaches the row cap before it fills hands a
/// cursor at the last row scanned, so the neighbors ranked behind the cap
/// stay reachable by paging.
#[tokio::test]
async fn neighbors_scan_cap_hands_a_cursor_past_the_last_row_scanned() {
    let rt = KhiveRuntime::memory().expect("in-memory runtime must succeed");
    let local = rt.authorize(Namespace::local()).expect("authorize local");
    let private = rt
        .authorize(Namespace::parse("private-n").expect("valid namespace"))
        .expect("authorize private");
    let mut builder = VerbRegistryBuilder::new();
    builder.register(KgPack::new(rt.clone()));
    let registry = builder.build().expect("registry build");
    let pack = KgPack::new(rt);
    let call = |private_caller: bool, verb: &'static str, params: serde_json::Value| {
        let (pack, registry) = (&pack, &registry);
        let token = if private_caller { &private } else { &local };
        async move {
            pack.dispatch(verb, params, registry, token)
                .await
                .unwrap_or_else(|error| panic!("{verb}: {error}"))
        }
    };
    let entity = |private_caller: bool, name: String| {
        let call = &call;
        async move {
            call(
                private_caller,
                "create",
                json!({"kind": "entity", "name": name, "entity_kind": "concept"}),
            )
            .await["id"]
                .clone()
        }
    };

    let anchor = entity(false, "CapAnchor".into()).await;
    let readable = entity(false, "CapReadable".into()).await;
    let link = |target: serde_json::Value, weight: f64| {
        let (call, anchor) = (&call, &anchor);
        async move {
            call(
                false,
                "link",
                json!({"source_id": anchor, "target_id": target, "relation": "supports", "weight": weight}),
            )
            .await;
        }
    };
    // More neighbors outside the read scope than one scan may read, all
    // ranked ahead of the one neighbor the caller may read.
    for index in 0..=MESSAGE_NEIGHBOR_SCAN_CAP {
        let target = entity(true, format!("CapDropped {index}")).await;
        link(target, 0.9).await;
    }
    link(readable.clone(), 0.5).await;

    let mut seen = Vec::new();
    let mut after: Option<String> = None;
    let mut pages = Vec::new();
    for _ in 0..4 {
        let mut params = json!({"id": anchor, "limit": 1, "projection": "summary"});
        if let Some(cursor) = &after {
            params["after"] = json!(cursor);
        }
        let page = call(false, "neighbors", params).await;
        let hits = page["neighbors"].as_array().expect("page");
        pages.push((
            hits.len(),
            page.get("scan_incomplete").cloned(),
            page["next_after"].is_string(),
        ));
        seen.extend(hits.iter().map(|hit| hit["id"].clone()));
        match page["next_after"].as_str() {
            Some(cursor) => after = Some(cursor.to_string()),
            None => break,
        }
    }
    assert_eq!(
        pages,
        vec![(0, Some(json!(true)), true), (1, None, false)],
        "a capped page hands a cursor; the next page reaches the readable neighbor"
    );
    assert_eq!(seen, vec![readable], "the readable neighbor, once");
}
