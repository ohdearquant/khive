// ── exclude_tags and source_id on recall hits ────────────────────────────────

/// `exclude_tags` drops memories whose stored tags include any excluded value,
/// after `tags`/`tag_mode` and before ranking and `limit`; untagged memories
/// and memories tagged only with other values survive.
#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn recall_exclude_tags_drops_own_run_writes_and_keeps_the_rest() {
    let registry = make_registry(make_runtime());
    let mut ids = Vec::new();
    for (content, tags) in [
        (
            "exclusion regression shared target one",
            json!(["run:a", "shared"]),
        ),
        (
            "exclusion regression shared target two",
            json!(["run:b", "shared"]),
        ),
        ("exclusion regression shared target three", Value::Null),
    ] {
        let mut args = json!({"content": content, "salience": 0.9});
        if !tags.is_null() {
            args["tags"] = tags;
        }
        let stored = registry
            .dispatch("memory.remember", args)
            .await
            .expect("remember");
        ids.push(stored["id"].as_str().unwrap().to_owned());
    }
    let recall = |args: Value| {
        let registry = &registry;
        async move {
            let hits = registry
                .dispatch("memory.recall", args)
                .await
                .expect("recall");
            hits.as_array()
                .unwrap()
                .iter()
                .filter_map(|h| h["id"].as_str().map(str::to_owned))
                .collect::<Vec<_>>()
        }
    };

    let all = recall(json!({"query": "exclusion regression shared target", "limit": 20})).await;
    for id in &ids {
        assert!(all.contains(id), "no-filter recall must return {id}");
    }

    let excluded = recall(json!({
        "query": "exclusion regression shared target",
        "limit": 20,
        "exclude_tags": ["run:a"]
    }))
    .await;
    assert!(!excluded.contains(&ids[0]), "run:a memory must be excluded");
    assert!(excluded.contains(&ids[1]), "run:b memory must survive");
    assert!(excluded.contains(&ids[2]), "untagged memory must survive");

    // Combined with an inclusive filter: tags narrows to "shared", exclude drops run:b.
    let combined = recall(json!({
        "query": "exclusion regression shared target",
        "limit": 20,
        "tags": ["shared"],
        "exclude_tags": ["run:b"]
    }))
    .await;
    assert_eq!(
        combined,
        vec![ids[0].clone()],
        "only run:a carries shared and is not excluded"
    );

    // Empty list is a no-op, not an error.
    let empty = recall(
        json!({"query": "exclusion regression shared target", "limit": 20, "exclude_tags": []}),
    )
    .await;
    assert_eq!(empty.len(), all.len());
}

/// `include_source_id=true` puts the annotates target on every hit and null
/// where a memory has no source; the default response shape is unchanged.
#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn recall_include_source_id_reads_the_annotates_edge() {
    let registry = make_registry(make_runtime());
    let source = registry
        .dispatch(
            "create",
            json!({"kind": "person", "name": "Provenance Source", "description": "source entity"}),
        )
        .await
        .expect("create source entity");
    let source_id = source["id"].as_str().unwrap().to_owned();

    let with_source = registry
        .dispatch(
            "memory.remember",
            json!({"content": "provenance regression shared target alpha", "salience": 0.9, "source_id": source_id}),
        )
        .await
        .expect("remember with source");
    let with_source_id = with_source["id"].as_str().unwrap().to_owned();
    let without = registry
        .dispatch(
            "memory.remember",
            json!({"content": "provenance regression shared target beta", "salience": 0.9}),
        )
        .await
        .expect("remember without source");
    let without_id = without["id"].as_str().unwrap().to_owned();

    let plain = registry
        .dispatch(
            "memory.recall",
            json!({"query": "provenance regression shared target", "limit": 20}),
        )
        .await
        .expect("recall default");
    for hit in plain.as_array().unwrap() {
        assert!(
            hit.get("source_id").is_none(),
            "default shape carries no source_id; got {hit}"
        );
    }

    let hits = registry
        .dispatch(
            "memory.recall",
            json!({"query": "provenance regression shared target", "limit": 20, "include_source_id": true}),
        )
        .await
        .expect("recall with source ids");
    let by_id: std::collections::HashMap<String, Value> = hits
        .as_array()
        .unwrap()
        .iter()
        .map(|h| (h["id"].as_str().unwrap().to_owned(), h["source_id"].clone()))
        .collect();
    assert_eq!(
        by_id.get(&with_source_id),
        Some(&json!(source_id)),
        "sourced memory carries its source"
    );
    assert_eq!(
        by_id.get(&without_id),
        Some(&Value::Null),
        "unsourced memory carries null, not absence"
    );
}

/// A source the caller reads keeps its id when the source and the memory sit in
/// different namespaces, including when the recall names the memory's namespace;
/// a source outside the caller's read set reads null, with no error and nothing
/// on the hit or the response that counts what was withheld.
#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn recall_source_id_follows_the_callers_whole_read_set() {
    let rt = make_runtime();
    let writer = st_registry(
        rt.clone(),
        "source-writer",
        &["fixture-kg", "fixture-memory", "fixture-elsewhere"],
        &[],
    );
    let reader = st_registry(
        rt,
        "source-reader",
        &["fixture-kg", "fixture-memory"],
        &[],
    );

    let mut sources = Vec::new();
    for (name, namespace) in [
        ("Readable provenance source", "fixture-kg"),
        ("Unreadable provenance source", "fixture-elsewhere"),
    ] {
        let created = writer
            .dispatch(
                "create",
                json!({"kind": "concept", "name": name, "namespace": namespace, "skip_dedup_check": true}),
            )
            .await
            .expect("create source entity");
        sources.push(created["id"].as_str().unwrap().to_owned());
    }
    let mut memories = Vec::new();
    for (content, source) in [
        ("read set provenance alpha", &sources[0]),
        ("read set provenance beta", &sources[1]),
    ] {
        let stored = writer
            .dispatch(
                "memory.remember",
                json!({"content": content, "salience": 0.9, "source_id": source, "namespace": "fixture-memory"}),
            )
            .await
            .expect("remember with source");
        assert!(stored["edge_id"].is_string(), "annotates edge written: {stored}");
        memories.push(stored["id"].as_str().unwrap().to_owned());
    }

    async fn recall_sources(
        registry: &khive_runtime::VerbRegistry,
        namespace: Option<&str>,
    ) -> std::collections::HashMap<String, Value> {
        let mut args = json!({
            "query": "read set provenance",
            "limit": 20,
            "include_source_id": true,
            "fusion_strategy": "keyword_only",
            "config": {"scoring": {"mmr_penalty": 0.0}}
        });
        if let Some(namespace) = namespace {
            args["namespace"] = json!(namespace);
        }
        let hits = registry
            .dispatch("memory.recall", args)
            .await
            .expect("recall with source ids");
        hits.as_array()
            .expect("recall returns a bare array, with no envelope beside the hits")
            .iter()
            .map(|h| (h["id"].as_str().unwrap().to_owned(), h.clone()))
            .collect()
    }
    fn keys(hit: Option<&Value>) -> Vec<String> {
        let mut keys: Vec<String> = hit
            .and_then(Value::as_object)
            .expect("hit present")
            .keys()
            .cloned()
            .collect();
        keys.sort();
        keys
    }

    // Control: a caller that reads all three namespaces sees both sources, so the
    // edge to the unreadable source exists and only the read set hides it.
    let wide = recall_sources(&writer, None).await;
    assert_eq!(wide[&memories[0]]["source_id"], json!(sources[0]));
    assert_eq!(wide[&memories[1]]["source_id"], json!(sources[1]));

    for namespace in [Some("fixture-memory"), None] {
        let by_id = recall_sources(&reader, namespace).await;
        assert_eq!(
            by_id.get(&memories[0]).map(|h| &h["source_id"]),
            Some(&json!(sources[0])),
            "a source in the caller's read set is named (namespace {namespace:?})"
        );
        assert_eq!(
            by_id.get(&memories[1]).map(|h| &h["source_id"]),
            Some(&Value::Null),
            "a source outside the caller's read set is null (namespace {namespace:?})"
        );
        // The null hit carries exactly the keys the named hit does: nothing
        // marks or counts what was withheld.
        assert_eq!(
            keys(by_id.get(&memories[1])),
            keys(by_id.get(&memories[0])),
            "namespace {namespace:?}"
        );
    }
}
