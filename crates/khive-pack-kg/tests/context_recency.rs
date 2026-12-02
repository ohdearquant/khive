//! `context` neighbour order among equal weights and supersession, through the public
//! registry dispatch.
use chrono::Utc;
use khive_pack_kg::KgPack;
use khive_runtime::{
    BackendId, KhiveRuntime, Namespace, RuntimeConfig, VerbRegistry, VerbRegistryBuilder,
};
use khive_storage::types::{Edge, LinkId};
use khive_storage::{EdgeRelation, Note};
use serde_json::{json, Value};
use uuid::Uuid;

const BASE: i64 = 1_700_000_000_000_000;

struct Fixture {
    runtime: KhiveRuntime,
    registry: VerbRegistry,
}

fn fixture() -> Fixture {
    let runtime = KhiveRuntime::new(RuntimeConfig {
        db_path: None,
        backend_id: BackendId::parse("main").unwrap(),
        ..RuntimeConfig::no_embeddings()
    })
    .unwrap();
    let mut builder = VerbRegistryBuilder::new();
    builder.register(KgPack::new(runtime.clone()));
    let registry = builder.build().unwrap();
    runtime.install_edge_rules(registry.all_edge_rules());
    registry.call_register_entity_type_validators(&runtime);
    Fixture { runtime, registry }
}

impl Fixture {
    async fn entity(&self, name: &str) -> Uuid {
        let created = self
            .registry
            .dispatch(
                "create",
                json!({"kind": "concept", "name": name, "skip_dedup_check": true}),
            )
            .await
            .unwrap();
        Uuid::parse_str(created["id"].as_str().unwrap()).unwrap()
    }

    async fn note(&self, name: &str, id: Uuid, created_at: i64) -> Note {
        let mut note = Note::new("local", "observation", format!("{name} body.")).with_name(name);
        note.id = id;
        note.created_at = created_at;
        note.updated_at = created_at;
        self.put(&note).await;
        note
    }

    async fn put(&self, note: &Note) {
        let token = self
            .runtime
            .authorize(Namespace::parse(&note.namespace).unwrap())
            .unwrap();
        self.runtime
            .notes(&token)
            .unwrap()
            .upsert_note(note.clone())
            .await
            .unwrap();
    }

    async fn edge(&self, source: Uuid, target: Uuid, relation: EdgeRelation, weight: f64) {
        let token = self.runtime.authorize(Namespace::local()).unwrap();
        let now = Utc::now();
        self.runtime
            .graph(&token)
            .unwrap()
            .upsert_edge(Edge {
                id: LinkId(Uuid::new_v4()),
                namespace: "local".into(),
                source_id: source,
                target_id: target,
                relation,
                weight,
                created_at: now,
                updated_at: now,
                deleted_at: None,
                metadata: None,
                target_backend: None,
            })
            .await
            .unwrap();
    }

    async fn context(&self, args: Value) -> Value {
        self.registry.dispatch("context", args).await.unwrap()
    }

    /// `count` notes annotating `anchor` at one weight, dated oldest to newest with
    /// UUIDs ascending in the same order, so a UUID-ordered cut keeps the oldest.
    async fn dated_group(&self, anchor: Uuid, seed: u128, count: u128, weight: f64) -> Vec<Uuid> {
        let mut ids = Vec::new();
        for i in 0..count {
            let id = Uuid::from_u128(seed + i);
            self.note(
                &format!("Observation {seed:x}-{i}"),
                id,
                BASE + i as i64 * 1_000,
            )
            .await;
            self.edge(id, anchor, EdgeRelation::Annotates, weight).await;
            ids.push(id);
        }
        ids
    }
}

fn neighbor_ids(response: &Value, anchor: usize) -> Vec<Uuid> {
    response["anchors"][anchor]["neighbors"]
        .as_array()
        .unwrap()
        .iter()
        .map(|neighbor| Uuid::parse_str(neighbor["id"].as_str().unwrap()).unwrap())
        .collect()
}

fn incoming(anchors: &[Uuid], fanout: u32) -> Value {
    json!({"entity_ids": anchors, "hops": 1, "direction": "incoming", "fanout": fanout, "budget": 65536})
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn equal_weight_notes_return_the_newest_within_the_fanout() {
    let f = fixture();
    let anchor = f.entity("Recency anchor").await;
    let notes = f.dated_group(anchor, 0x1000, 6, 0.5).await;
    let response = f.context(incoming(&[anchor], 2)).await;
    // The storage order alone keeps notes[0] and notes[1].
    assert_eq!(
        neighbor_ids(&response, 0),
        vec![notes[5], notes[4]],
        "{response}"
    );
    // Six rows fit inside the first window of eight, so the group is complete.
    assert!(response.get("recency_incomplete").is_none(), "{response}");
    let edges = response["edges"].as_array().unwrap();
    assert_eq!(edges.len(), 2, "{response}");
    assert_eq!(edges[0]["source_id"], json!(notes[5]));
    assert_eq!(edges[1]["source_id"], json!(notes[4]));
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn a_tie_group_larger_than_the_window_is_named_once_in_expansion_order() {
    let f = fixture();
    let cut = f.entity("Cut group").await;
    let separated = f.entity("Separated group").await;
    let small = f.entity("Small group").await;
    let also_cut = f.entity("Second cut group").await;
    let cut_notes = f.dated_group(cut, 0x1000, 6, 0.5).await;
    // One heavier row is the whole kept set, and the window's last row is lighter.
    let heavier = Uuid::from_u128(0x2fff);
    f.note("Heavier observation", heavier, BASE).await;
    f.edge(heavier, separated, EdgeRelation::Annotates, 0.9)
        .await;
    f.dated_group(separated, 0x2000, 6, 0.5).await;
    f.dated_group(small, 0x3000, 3, 0.5).await;
    f.dated_group(also_cut, 0x4000, 6, 0.5).await;
    let response = f
        .context(incoming(&[cut, separated, small, also_cut, cut], 1))
        .await;
    // Fanout one reads a window of four: the cut group keeps the newest of the four
    // lowest UUIDs, and two newer rows of its weight lie past the window.
    assert_eq!(neighbor_ids(&response, 0), vec![cut_notes[3]], "{response}");
    assert_eq!(neighbor_ids(&response, 1), vec![heavier], "{response}");
    assert_eq!(
        response["recency_incomplete"],
        json!([cut, also_cut]),
        "{response}"
    );
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn a_superseded_note_is_shown_as_its_newest_readable_replacement() {
    let f = fixture();
    let anchor = f.entity("Superseded anchor").await;
    let original = f.note("Original observation", Uuid::new_v4(), BASE).await;
    f.edge(original.id, anchor, EdgeRelation::Annotates, 0.5)
        .await;
    let revision = f.note("Revision", Uuid::new_v4(), BASE + 2_000).await;
    let older_revision = f.note("Older revision", Uuid::new_v4(), BASE + 1_000).await;
    for successor in [&revision, &older_revision] {
        f.edge(successor.id, original.id, EdgeRelation::Supersedes, 1.0)
            .await;
    }
    let response = f.context(incoming(&[anchor], 10)).await;
    assert_eq!(neighbor_ids(&response, 0), vec![revision.id], "{response}");
    let neighbor = &response["anchors"][0]["neighbors"][0];
    assert_eq!(neighbor["name"], "Revision");
    assert_eq!(neighbor["substrate"], "note");
    assert_eq!(neighbor["via_supersedes"], json!(original.id));
    assert_eq!(neighbor["superseded"], json!([original.id]));
    assert!(neighbor.get("supersession_incomplete").is_none());
    assert_eq!(neighbor["relation"], "annotates");
    assert_eq!(neighbor["weight"], json!(0.5));
    let edges = response["edges"].as_array().unwrap();
    assert_eq!(edges.len(), 1, "{response}");
    assert_eq!(edges[0]["source_id"], json!(original.id));
    assert_eq!(edges[0]["source_name"], "Original observation");
    assert_eq!(edges[0]["target_id"], json!(anchor));

    let latest = f
        .note("Latest revision", Uuid::new_v4(), BASE + 3_000)
        .await;
    f.edge(latest.id, revision.id, EdgeRelation::Supersedes, 1.0)
        .await;
    let response = f.context(incoming(&[anchor], 10)).await;
    assert_eq!(neighbor_ids(&response, 0), vec![latest.id], "{response}");
    let neighbor = &response["anchors"][0]["neighbors"][0];
    assert_eq!(neighbor["superseded"], json!([original.id, revision.id]));
    assert_eq!(response["edges"][0]["source_id"], json!(original.id));
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn a_replacement_already_listed_collapses_and_the_cut_takes_the_next_row() {
    let f = fixture();
    let anchor = f.entity("Collapse anchor").await;
    let current = f
        .note("Current observation", Uuid::new_v4(), BASE + 5_000)
        .await;
    let old = f.note("Old observation", Uuid::new_v4(), BASE).await;
    let other = f
        .note("Other observation", Uuid::new_v4(), BASE + 1_000)
        .await;
    for (note, weight) in [(&current, 0.9), (&old, 0.8), (&other, 0.7)] {
        f.edge(note.id, anchor, EdgeRelation::Annotates, weight)
            .await;
    }
    f.edge(current.id, old.id, EdgeRelation::Supersedes, 1.0)
        .await;
    let response = f.context(incoming(&[anchor], 2)).await;
    assert_eq!(
        neighbor_ids(&response, 0),
        vec![current.id, other.id],
        "{response}"
    );
    assert!(
        !response.to_string().contains("via_supersedes"),
        "{response}"
    );
}

fn assert_shown_as_itself(response: &Value, original: &Note, hidden: &Note) {
    let neighbor = &response["anchors"][0]["neighbors"][0];
    assert_eq!(neighbor["id"], json!(original.id), "{response}");
    assert!(neighbor.get("via_supersedes").is_none(), "{response}");
    assert!(neighbor.get("superseded").is_none(), "{response}");
    assert!(
        !response.to_string().contains(&hidden.id.to_string()),
        "{response}"
    );
}

fn assert_substituted(response: &Value, original: &Note, replacement: &Note) {
    let neighbor = &response["anchors"][0]["neighbors"][0];
    assert_eq!(neighbor["id"], json!(replacement.id), "{response}");
    assert_eq!(neighbor["via_supersedes"], json!(original.id), "{response}");
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn an_unreadable_replacement_leaves_the_superseded_note_as_itself() {
    let f = fixture();
    let anchor = f.entity("Unreadable replacement anchor").await;
    let original = f.note("Original observation", Uuid::new_v4(), BASE).await;
    f.edge(original.id, anchor, EdgeRelation::Annotates, 0.5)
        .await;
    let mut replacement = f.note("Replacement", Uuid::new_v4(), BASE + 1_000).await;
    f.edge(replacement.id, original.id, EdgeRelation::Supersedes, 1.0)
        .await;
    let args = incoming(&[anchor], 10);
    assert_substituted(&f.context(args.clone()).await, &original, &replacement);

    replacement.deleted_at = Some(BASE + 2_000);
    f.put(&replacement).await;
    assert_shown_as_itself(&f.context(args.clone()).await, &original, &replacement);
    replacement.deleted_at = None;
    f.put(&replacement).await;
    assert_substituted(&f.context(args.clone()).await, &original, &replacement);

    replacement.namespace = "private".into();
    f.put(&replacement).await;
    assert_shown_as_itself(&f.context(args.clone()).await, &original, &replacement);
    replacement.namespace = "local".into();
    f.put(&replacement).await;
    assert_substituted(&f.context(args).await, &original, &replacement);
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn neighbors_keeps_the_storage_order_and_its_cursor_visits_each_row_once() {
    let f = fixture();
    let anchor = f.entity("Storage order anchor").await;
    let notes = f.dated_group(anchor, 0x1000, 6, 0.5).await;
    let mut walked = Vec::new();
    let mut after: Option<String> = None;
    for _ in 0..10 {
        let mut args = json!({"id": anchor, "direction": "in", "limit": 2});
        if let Some(cursor) = &after {
            args["after"] = json!(cursor);
        }
        let page = f.registry.dispatch("neighbors", args).await.unwrap();
        walked.extend(
            page["neighbors"]
                .as_array()
                .unwrap()
                .iter()
                .map(|neighbor| Uuid::parse_str(neighbor["id"].as_str().unwrap()).unwrap()),
        );
        match page["next_after"].as_str() {
            Some(next) => after = Some(next.to_owned()),
            None => break,
        }
    }
    // Weight descending, then node UUID ascending: here the oldest first, each once.
    assert_eq!(walked, notes);
    let mut newest_first = notes.clone();
    newest_first.reverse();
    let response = f.context(incoming(&[anchor], 6)).await;
    assert_eq!(neighbor_ids(&response, 0), newest_first, "{response}");
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn distinct_weights_keep_the_weight_order_whatever_the_dates() {
    let f = fixture();
    let anchor = f.entity("Weight order anchor").await;
    let oldest = f.note("Oldest", Uuid::new_v4(), BASE).await;
    let middle = f.note("Middle", Uuid::new_v4(), BASE + 1_000).await;
    let newest = f.note("Newest", Uuid::new_v4(), BASE + 2_000).await;
    for (note, weight) in [(&oldest, 0.9), (&middle, 0.7), (&newest, 0.8)] {
        f.edge(note.id, anchor, EdgeRelation::Annotates, weight)
            .await;
    }
    let response = f.context(incoming(&[anchor], 10)).await;
    assert_eq!(
        neighbor_ids(&response, 0),
        vec![oldest.id, newest.id, middle.id],
        "{response}"
    );
    assert!(response.get("recency_incomplete").is_none(), "{response}");
}
