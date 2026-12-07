//! Public neighbors paging across rows removed by the destination or mailbox view.

use chrono::Utc;
use khive_pack_kg::KgPack;
use khive_runtime::pack::PackRuntime;
use khive_runtime::{
    runtime_error_value, DomainDisposition, KhiveRuntime, Namespace, NamespaceToken, RuntimeConfig,
    RuntimeError, VerbRegistry, VerbRegistryBuilder,
};
use khive_storage::types::{LinkId, NeighborCursor};
use khive_storage::{Edge, EdgeRelation, Entity, Note};
use serde_json::{json, Value};
use uuid::Uuid;

const ANCHOR: u128 = 1;
const HIDDEN_START: u128 = 10_000;
const CAP: usize = 10_000;

struct Fixture {
    runtime: KhiveRuntime,
    token: NamespaceToken,
    pack: KgPack,
    registry: VerbRegistry,
    // Runtime and all pack/registry clones are dropped before the database directory.
    _directory: tempfile::TempDir,
}

impl Fixture {
    async fn new(project: bool) -> Self {
        let directory = tempfile::tempdir().unwrap();
        let runtime = KhiveRuntime::new_for_test(RuntimeConfig {
            db_path: Some(directory.path().join("neighbors.db")),
            ..RuntimeConfig::no_embeddings()
        })
        .unwrap();
        let token = runtime
            .authorize_with_visibility(
                Namespace::local(),
                if project {
                    vec![Namespace::parse("project").unwrap()]
                } else {
                    vec![]
                },
            )
            .unwrap();
        let mut builder = VerbRegistryBuilder::new();
        builder.register(KgPack::new(runtime.clone()));
        let registry = builder.build().unwrap();
        let pack = KgPack::new(runtime.clone());
        let f = Self {
            runtime,
            token,
            pack,
            registry,
            _directory: directory,
        };
        f.entities("local", vec![(ANCHOR, "local", 0.0)], false)
            .await;
        f
    }

    async fn call(&self, args: Value) -> Result<Value, RuntimeError> {
        self.pack
            .dispatch("neighbors", args, &self.registry, &self.token)
            .await
    }

    fn args(&self) -> Value {
        json!({"id":Uuid::from_u128(ANCHOR),"direction":"out","limit":2,"projection":"summary"})
    }

    async fn entities(&self, edge_namespace: &str, rows: Vec<(u128, &str, f64)>, link: bool) {
        let entities = rows
            .iter()
            .map(|(id, namespace, _)| {
                let mut entity = Entity::new(*namespace, "concept", format!("neighbor {id}"));
                entity.id = Uuid::from_u128(*id);
                entity
            })
            .collect::<Vec<_>>();
        for batch in entities.chunks(500) {
            self.runtime
                .entities(&self.token)
                .unwrap()
                .upsert_entities(batch.to_vec())
                .await
                .unwrap();
        }
        if link {
            self.edges(
                edge_namespace,
                rows.into_iter()
                    .map(|(id, _, weight)| (id, weight))
                    .collect(),
            )
            .await;
        }
    }

    async fn edges(&self, namespace: &str, rows: Vec<(u128, f64)>) {
        let token = self
            .runtime
            .authorize(Namespace::parse(namespace).unwrap())
            .unwrap();
        let now = Utc::now();
        let edges = rows
            .into_iter()
            .map(|(id, weight)| Edge {
                id: LinkId(Uuid::from_u128(id + 1_000_000)),
                namespace: namespace.into(),
                source_id: Uuid::from_u128(ANCHOR),
                target_id: Uuid::from_u128(id),
                relation: EdgeRelation::Supports,
                weight,
                created_at: now,
                updated_at: now,
                deleted_at: None,
                metadata: None,
                target_backend: None,
            })
            .collect::<Vec<_>>();
        for batch in edges.chunks(500) {
            self.runtime
                .graph(&token)
                .unwrap()
                .upsert_edges(batch.to_vec())
                .await
                .unwrap();
        }
    }

    async fn hidden(&self, count: usize, mailbox: bool, weight: f64) {
        let ids = (0..count)
            .map(|i| HIDDEN_START + i as u128)
            .collect::<Vec<_>>();
        if mailbox {
            let notes = ids.iter().map(|id| {
                let mut note = Note::new("local", "message", "Another mailbox's message")
                    .with_properties(json!({"direction":"inbound","to_actor":"someone-else","from_actor":"sender"}));
                note.id = Uuid::from_u128(*id);
                note
            }).collect::<Vec<_>>();
            for batch in notes.chunks(500) {
                self.runtime
                    .notes(&self.token)
                    .unwrap()
                    .upsert_notes(batch.to_vec())
                    .await
                    .unwrap();
            }
        } else {
            self.entities(
                "local",
                ids.iter().map(|id| (*id, "private", weight)).collect(),
                false,
            )
            .await;
        }
        self.edges("local", ids.into_iter().map(|id| (id, weight)).collect())
            .await;
    }
}

fn ids(page: &Value) -> Vec<u128> {
    page["neighbors"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| {
            Uuid::parse_str(row["id"].as_str().unwrap())
                .unwrap()
                .as_u128()
        })
        .collect()
}

fn assert_unavailable(error: RuntimeError) {
    let value = runtime_error_value(error, DomainDisposition::NotCommitted);
    assert_eq!(value["kind"], "unavailable", "{value}");
    assert_eq!(value["code"], "neighbor_cursor_unavailable", "{value}");
    assert_eq!(value["details"]["reason"], "neighbor_cursor_unavailable");
    assert_eq!(value["retryable"], false);
    let text = value["message"].as_str().unwrap();
    assert!(
        text.contains("process restarts or is replaced by a deploy"),
        "{value}"
    );
    assert!(
        text.contains("List again from the start without after."),
        "{value}"
    );
}

#[tokio::test]
async fn capped_empty_pages_resume_past_destination_and_mailbox_screens() {
    for mailbox in [false, true] {
        let f = Fixture::new(false).await;
        f.hidden(CAP + 1, mailbox, 0.9).await;
        f.entities(
            "local",
            vec![(10, "local", 0.5), (11, "local", 0.4), (12, "local", 0.3)],
            true,
        )
        .await;
        let mut args = f.args();
        let first = f.call(args.clone()).await.unwrap();
        assert!(ids(&first).is_empty(), "{first}");
        assert_eq!(first["scan_incomplete"], true);
        let cursor = first["next_after"]
            .as_str()
            .expect("capped empty page can advance");
        assert!(!cursor.starts_with('{'));
        assert_eq!(cursor.len(), 108);
        // Only benign fixture identifiers are compared; no private identifier is
        // reflected in the encrypted token or the returned page.
        let rendered = first.to_string();
        for id in HIDDEN_START..HIDDEN_START + (CAP + 1) as u128 {
            assert!(!rendered.contains(&Uuid::from_u128(id).to_string()));
        }
        args["after"] = json!(cursor);
        let second = f.call(args.clone()).await.unwrap();
        assert_eq!(ids(&second), vec![10, 11]);
        assert!(second.get("scan_incomplete").is_none());
        let visible_cursor = second["next_after"].as_str().unwrap();
        let decoded: NeighborCursor = serde_json::from_str(visible_cursor).unwrap();
        assert_eq!(decoded.node_id, Uuid::from_u128(11));
        assert_eq!(decoded.edge_id, Uuid::from_u128(1_000_011));
        assert_eq!(decoded.weight, 0.4);
        args["after"] = json!(visible_cursor);
        let third = f.call(args).await.unwrap();
        assert_eq!(ids(&third), vec![12]);
        assert!(third["next_after"].is_null());
        assert!(third.get("scan_incomplete").is_none());

        if !mailbox {
            // A replacement runtime has no matching issuing context even in the
            // same test process. The codec's wrong-process-key test lives in Runtime.
            let replacement = Fixture::new(false).await;
            let mut resumed = replacement.args();
            resumed["after"] = json!(cursor);
            assert_unavailable(replacement.call(resumed).await.unwrap_err());
            for (field, value) in [
                ("limit", json!(3)),
                ("projection", json!("record")),
                ("include_entity_type", json!(true)),
                ("min_weight", json!(0.1)),
            ] {
                let mut changed = f.args();
                changed["after"] = json!(cursor);
                changed[field] = value;
                assert_unavailable(f.call(changed).await.unwrap_err());
            }
        }
    }
}

#[tokio::test]
async fn cross_namespace_continuation_retains_every_visible_row_in_order() {
    let f = Fixture::new(true).await;
    f.hidden(CAP, false, 0.8).await;
    f.entities(
        "local",
        vec![(20, "local", 0.95), (21, "local", 0.79), (22, "local", 0.6)],
        true,
    )
    .await;
    f.entities(
        "project",
        vec![
            (30, "project", 0.99),
            (31, "project", 0.9),
            (32, "project", 0.85),
            (33, "project", 0.75),
            (34, "project", 0.65),
        ],
        true,
    )
    .await;
    let mut args = f.args();
    let mut seen = Vec::new();
    let mut pages = Vec::new();
    let mut exhausted = false;
    for _ in 0..8 {
        let page = f.call(args.clone()).await.unwrap();
        seen.extend(ids(&page));
        let next = page["next_after"].as_str().map(str::to_owned);
        pages.push(page);
        match next {
            Some(next) => args["after"] = json!(next),
            None => {
                exhausted = true;
                break;
            }
        }
    }
    assert!(exhausted, "{pages:?}");
    assert_eq!(seen, vec![30, 20, 31, 32, 21, 33, 34, 22]);
    assert_eq!(pages.len(), 4);
    assert_eq!(ids(&pages[0]), vec![30, 20]);
    assert!(pages[0]["next_after"].as_str().unwrap().starts_with('{'));
    assert!(pages[0].get("scan_incomplete").is_none(), "{}", pages[0]);
    assert_eq!(pages[1]["scan_incomplete"], true);
    assert!(!pages[1]["next_after"].as_str().unwrap().starts_with('{'));
    // Local .79 is beyond the capped local .8 boundary, but before a later
    // project .75 boundary. Choosing the later boundary would skip this row.
    assert_eq!(ids(&pages[2]), vec![21, 33]);
}

#[tokio::test]
async fn ordinary_visible_json_cursor_and_unlimited_shape_stay_compatible() {
    let f = Fixture::new(false).await;
    f.entities(
        "local",
        vec![(10, "local", 0.5), (11, "local", 0.4), (12, "local", 0.3)],
        true,
    )
    .await;
    let first = f.call(f.args()).await.unwrap();
    let expected = serde_json::to_string(&NeighborCursor {
        weight: 0.4,
        node_id: Uuid::from_u128(11),
        edge_id: Uuid::from_u128(1_000_011),
    })
    .unwrap();
    assert_eq!(first["next_after"], expected);
    assert!(first.get("scan_incomplete").is_none());
    let mut args = f.args();
    args["after"] = json!(expected);
    let second = f.call(args).await.unwrap();
    assert_eq!(ids(&second), vec![12]);
    assert!(second["next_after"].is_null());
    let array = f
        .call(json!({"id":Uuid::from_u128(ANCHOR),"direction":"out"}))
        .await
        .unwrap();
    assert_eq!(array.as_array().unwrap().len(), 3);
    assert!(array
        .as_array()
        .unwrap()
        .iter()
        .all(|row| row["source_id"] == json!(Uuid::from_u128(ANCHOR))));
}

#[tokio::test]
async fn malformed_non_json_after_uses_the_named_cursor_refusal() {
    let f = Fixture::new(false).await;
    for malformed in ["   ", "123"] {
        let mut args = f.args();
        args["after"] = json!(malformed);
        assert_unavailable(f.call(args).await.unwrap_err());
    }
}

#[tokio::test]
async fn zero_page_limit_still_returns_an_empty_page() {
    let f = Fixture::new(false).await;
    f.entities("local", vec![(10, "local", 0.5)], true).await;
    let mut args = f.args();
    args["limit"] = json!(0);
    let page = f.call(args).await.unwrap();
    assert_eq!(page["neighbors"], json!([]));
    assert!(page["next_after"].is_null());
    assert!(page.get("scan_incomplete").is_none());
    assert_eq!(ids(&f.call(f.args()).await.unwrap()), vec![10]);
}
