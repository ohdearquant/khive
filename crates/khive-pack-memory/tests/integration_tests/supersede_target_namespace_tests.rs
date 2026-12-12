// ADR-021 Delta 4: every writer of a `supersedes` edge onto a memory row applies
// `memory.apply_batch`'s old-row namespace rule. Each refusal runs beside a
// control that the same write is admitted for an allowed target.

async fn st_recall_ids(registry: &khive_runtime::VerbRegistry, query: &str) -> Vec<String> {
    registry
        .dispatch(
            "memory.recall",
            json!({
                "query": query,
                "limit": 10,
                "fusion_strategy": "keyword_only",
                "config": {"scoring": {"mmr_penalty": 0.0}}
            }),
        )
        .await
        .expect("recall")
        .as_array()
        .expect("recall returns an array")
        .iter()
        .filter_map(|hit| hit["id"].as_str().map(str::to_string))
        .collect()
}

fn st_registry(
    rt: KhiveRuntime,
    actor_id: &str,
    visible: &[&str],
    owned: &[&str],
) -> khive_runtime::VerbRegistry {
    let parse = |names: &[&str]| {
        names
            .iter()
            .map(|ns| Namespace::parse(ns).expect("namespace parses"))
            .collect::<Vec<_>>()
    };
    let mut builder = VerbRegistryBuilder::new();
    builder.with_actor_id(Some(actor_id.to_string()));
    if !visible.is_empty() {
        builder.with_visible_namespaces(parse(visible));
    }
    builder.with_owned_namespaces(parse(owned));
    builder.register(KgPack::new(rt.clone()));
    builder.register(MemoryPack::new(
        receipt_credentials::with_receipt_credentials(rt),
    ));
    builder.build().expect("registry builds")
}

async fn st_link(
    registry: &khive_runtime::VerbRegistry,
    source: Uuid,
    target: Uuid,
    relation: &str,
    namespace: &str,
) -> Result<Value, RuntimeError> {
    registry
        .dispatch(
            "link",
            json!({
                "source_id": source.to_string(),
                "target_id": target.to_string(),
                "relation": relation,
                "namespace": namespace
            }),
        )
        .await
}

fn st_refusal(result: Result<Value, RuntimeError>) -> String {
    match result {
        Err(error) => error.to_string(),
        Ok(value) => panic!("supersede_target_namespace_admitted: {value}"),
    }
}

#[tokio::test]
async fn link_and_apply_batch_refuse_unreadable_supersede_targets_as_unresolved() {
    let rt = make_runtime();
    let alice = make_registry_with_actor(rt.clone(), "alice");
    let bob = make_registry_with_actor(rt.clone(), "bob");
    let query = "heron roost survey supersede target rule";
    let bob_old = ab_seed(&bob, &format!("{query} bob original")).await;
    let alice_new = ab_seed(&alice, &format!("{query} alice replacement")).await;
    let alice_old = ab_seed(&alice, &format!("{query} alice earlier")).await;

    assert_eq!(
        ab_refusal_code(&rt, &alice, ab_supersede(bob_old, "heron revised")).await,
        "old-unresolved",
        "apply_batch reports an unreadable old row as unresolved"
    );
    st_link(&alice, alice_new, alice_old, "supersedes", "alice")
        .await
        .expect("control: a supersede between two own rows is written");
    assert_eq!(
        ab_source_namespace_edges(&rt, "alice", vec![alice_old], EdgeRelation::Supersedes)
            .await
            .len(),
        1
    );

    // A target the caller cannot read is refused exactly like an absent row,
    // so the refusal gives no evidence that the row exists.
    let message = st_refusal(st_link(&alice, alice_new, bob_old, "supersedes", "alice").await);
    let absent = Uuid::new_v4();
    let missing = st_refusal(st_link(&alice, alice_new, absent, "supersedes", "alice").await);
    assert_eq!(
        message.replace(&bob_old.to_string(), "<target>"),
        missing.replace(&absent.to_string(), "<target>"),
        "{message}"
    );
    assert!(
        ab_source_namespace_edges(&rt, "alice", vec![bob_old], EdgeRelation::Supersedes)
            .await
            .is_empty(),
        "a refused supersede stores no edge"
    );
}

#[tokio::test]
async fn refused_foreign_supersede_keeps_the_row_in_a_two_namespace_readers_recall() {
    let rt = make_runtime();
    let alice = make_registry_with_actor(rt.clone(), "alice");
    let bob = make_registry_with_actor(rt.clone(), "bob");
    let reader = st_registry(rt.clone(), "carol", &["alice", "bob"], &[]);
    let query = "kestrel ledge tally supersede target reader";
    let bob_old = ab_seed(&bob, &format!("{query} bob original")).await;
    let bob_own_old = ab_seed(&bob, &format!("{query} bob own earlier")).await;
    let bob_own_new = ab_seed(&bob, &format!("{query} bob own replacement")).await;
    let alice_new = ab_seed(&alice, &format!("{query} alice replacement")).await;

    st_link(&bob, bob_own_new, bob_own_old, "supersedes", "bob")
        .await
        .expect("control: bob supersedes his own row");
    let after_own = st_recall_ids(&reader, query).await;
    assert!(
        !after_own.contains(&bob_own_old.to_string()) && after_own.contains(&bob_old.to_string()),
        "control: an own-namespace supersede hides only its target from this reader: {after_own:?}"
    );

    assert!(st_link(&alice, alice_new, bob_old, "supersedes", "alice")
        .await
        .is_err());
    let after = st_recall_ids(&reader, query).await;
    assert!(
        after.contains(&bob_old.to_string()),
        "the reader keeps bob's row: {after:?}"
    );
}

#[tokio::test]
async fn non_memory_source_supersede_onto_foreign_memory_is_refused() {
    let rt = make_runtime();
    let bob = make_registry_with_actor(rt.clone(), "bob");
    let alice = make_registry_with_actor(rt.clone(), "alice");
    let bob_old = ab_seed(&bob, "grebe colony census bob original").await;
    let alice_old = ab_seed(&alice, "grebe colony census alice earlier").await;
    let token = rt
        .authorize(Namespace::parse("alice").unwrap())
        .expect("authorize alice");
    let observation = khive_storage::Note::new("alice", "observation", "grebe colony note");
    let observation_id = observation.id;
    rt.notes(&token)
        .unwrap()
        .upsert_note(observation)
        .await
        .expect("seed alice observation");

    st_link(&alice, observation_id, alice_old, "supersedes", "alice")
        .await
        .expect("control: the note supersedes an own memory row");
    st_refusal(st_link(&alice, observation_id, bob_old, "supersedes", "alice").await);
    assert!(
        ab_source_namespace_edges(&rt, "alice", vec![bob_old], EdgeRelation::Supersedes)
            .await
            .is_empty()
    );
}

#[tokio::test]
async fn supersede_targets_in_local_and_owned_namespaces_are_admitted() {
    let rt = make_runtime();
    let archive = make_registry_with_actor(rt.clone(), "alice:archive");
    let bob = make_registry_with_actor(rt.clone(), "bob");
    let local = rt
        .authorize(Namespace::parse("local").expect("local namespace"))
        .expect("authorize local");
    let alice = st_registry(rt.clone(), "alice", &[], &["alice:archive"]);
    let alice_new = ab_seed(&alice, "bittern call census alice replacement").await;
    let local_old = seed_memory_note(&rt, &local, "bittern call census shared original").await;
    let owned_old = ab_seed(&archive, "bittern call census archived original").await;
    let bob_old = ab_seed(&bob, "bittern call census bob original").await;

    st_link(&alice, alice_new, local_old, "supersedes", "alice")
        .await
        .expect("a shared-namespace target is admitted");
    st_link(&alice, alice_new, owned_old, "supersedes", "alice")
        .await
        .expect("an owned-namespace target is admitted");
    st_refusal(st_link(&alice, alice_new, bob_old, "supersedes", "alice").await);
    assert_eq!(
        ab_source_namespace_edges(
            &rt,
            "alice",
            vec![local_old, owned_old, bob_old],
            EdgeRelation::Supersedes
        )
        .await
        .len(),
        2
    );
}

#[tokio::test]
async fn supersede_refusal_names_the_target_namespace_only_when_readable() {
    let rt = make_runtime();
    let bob = make_registry_with_actor(rt.clone(), "bob");
    let blind = make_registry_with_actor(rt.clone(), "alice");
    let sighted = st_registry(rt.clone(), "alice", &["alice", "bob"], &[]);
    let alice_new = ab_seed(&blind, "plover nesting count alice replacement").await;
    let bob_old = ab_seed(&bob, "plover nesting count bob original").await;

    let hidden = st_refusal(st_link(&blind, alice_new, bob_old, "supersedes", "alice").await);
    let absent = Uuid::new_v4();
    let missing = st_refusal(st_link(&blind, alice_new, absent, "supersedes", "alice").await);
    assert!(!hidden.contains("namespace bob"), "{hidden}");
    assert_eq!(
        hidden.replace(&bob_old.to_string(), "<target>"),
        missing.replace(&absent.to_string(), "<target>"),
        "an unreadable target is refused like an absent one: {hidden}"
    );
    // An explicit `namespace` argument narrows the request's visible set to
    // that namespace, so the readable case omits it and writes in `local`. Its
    // source sits in `local` too, so only the superseded row's namespace refuses.
    let local_new = rt
        .create_note(
            &rt.authorize(Namespace::local()).expect("authorize local"),
            "memory",
            None,
            "plover nesting count local replacement",
            Some(0.7),
            Some(json!({"memory_type": "semantic"})),
            vec![],
        )
        .await
        .expect("create local replacement memory")
        .id;
    let named = st_refusal(
        sighted
            .dispatch(
                "link",
                json!({
                    "source_id": local_new.to_string(),
                    "target_id": bob_old.to_string(),
                    "relation": "supersedes"
                }),
            )
            .await,
    );
    assert!(named.contains("is in namespace bob"), "{named}");
}

#[tokio::test]
async fn other_relations_onto_foreign_memory_keep_their_current_rule() {
    let rt = make_runtime();
    let alice = make_registry_with_actor(rt.clone(), "alice");
    let bob = make_registry_with_actor(rt.clone(), "bob");
    let alice_src = ab_seed(&alice, "osprey relation sweep alice source").await;
    let bob_tgt = ab_seed(&bob, "osprey relation sweep bob target").await;
    for relation in ["annotates", "supports", "refutes"] {
        st_link(&alice, alice_src, bob_tgt, relation, "alice")
            .await
            .unwrap_or_else(|error| panic!("{relation} onto a foreign memory: {error}"));
    }
    st_refusal(st_link(&alice, alice_src, bob_tgt, "supersedes", "alice").await);
}

#[tokio::test]
async fn apply_batch_screens_old_rows_before_reporting_namespace_or_kind() {
    let rt = make_runtime();
    let alice = st_registry(rt.clone(), "alice", &[], &[]);
    let reader = st_registry(rt.clone(), "alice", &["bob"], &[]);
    let bob = make_registry_with_actor(rt.clone(), "bob");
    let memory_id = ab_seed(&bob, "tern colony tally").await;
    let token = rt
        .authorize(Namespace::parse("bob").unwrap())
        .expect("authorize fixture namespace");
    let note = khive_storage::Note::new("bob", "observation", "tern colony note");
    let note_id = note.id;
    rt.notes(&token)
        .unwrap()
        .upsert_note(note)
        .await
        .expect("seed observation");
    let entity = bob
        .dispatch(
            "create",
            json!({"kind": "concept", "name": "tern nesting", "namespace": "bob"}),
        )
        .await
        .expect("seed concept");
    let entity_id = ab_uuid(&entity["id"]);
    assert_eq!(
        rt.entities(&token)
            .unwrap()
            .get_entity(entity_id)
            .await
            .unwrap()
            .unwrap()
            .namespace,
        "bob"
    );
    let absent = Uuid::new_v4();
    let ids = [absent, memory_id, note_id, entity_id];
    let rows = || {
        ids.iter()
            .map(|&id| ab_supersede(id, "tern colony revised"))
            .collect()
    };

    let note_count = ab_note_count(&rt, "alice").await;
    for dry_run in [true, false] {
        let result = ab_apply(&alice, "hidden-targets", rows(), dry_run).await;
        let entries = result["entries"].as_array().unwrap();
        assert_eq!(entries.len(), ids.len());
        let absent_entry = &entries[0];
        assert_eq!(absent_entry["reason"]["code"], "old-unresolved");
        for (entry, id) in entries.iter().zip(ids) {
            let mut expected = absent_entry.clone();
            expected["id"] = json!(id);
            expected["reason"]["message"] = json!(format!("no row resolves from id {id}"));
            assert_eq!(entry, &expected);
            assert!(entry["old_namespace"].is_null());
            assert!(entry["new_id"].is_null());
        }
        assert_eq!(result["counts"]["refused"], ids.len());
        assert_eq!(result["counts"]["written"], 0);
    }
    assert_eq!(ab_note_count(&rt, "alice").await, note_count);
    assert!(ab_source_namespace_edges(&rt, "alice", ids.to_vec(), EdgeRelation::Supersedes)
        .await
        .is_empty());

    let result = ab_apply(&reader, "visible-targets", rows(), true).await;
    let entries = result["entries"].as_array().unwrap();
    assert_eq!(entries[0]["reason"]["code"], "old-unresolved");
    assert_eq!(entries[1]["reason"]["code"], "old-namespace");
    assert_eq!(entries[1]["old_namespace"], "bob");
    assert_eq!(entries[1]["reason"]["message"], "old row is in namespace bob");
    assert_eq!(entries[2]["reason"]["code"], "old-not-memory");
    assert_eq!(entries[2]["old_namespace"], "bob");
    assert!(entries[2]["reason"]["message"]
        .as_str()
        .is_some_and(|message| message.contains("observation")));
    assert_eq!(entries[3]["reason"]["code"], "old-not-memory");
    assert_eq!(result["counts"]["refused"], ids.len());
}
