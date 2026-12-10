//! Public forms.fields reads over graphs seeded with otherwise hard-to-create shared wordings.

use khive_pack_forms::{FormsPack, FIELDS_BUDGET_BYTES};
use khive_runtime::{KhiveRuntime, PackRegistry, RuntimeConfig, VerbRegistry, VerbRegistryBuilder};
use khive_storage::{Edge, Entity};
use khive_types::{EdgeRelation, Namespace, Pack};
use serde_json::{json, Value};
use uuid::Uuid;

use khive_pack_kg as _;

struct Store {
    runtime: KhiveRuntime,
    registry: VerbRegistry,
}

impl Store {
    fn new(visible: &[&str]) -> Self {
        let packs = vec!["kg".to_owned(), FormsPack::NAME.to_owned()];
        let runtime = KhiveRuntime::new(RuntimeConfig {
            db_path: None,
            packs: packs.clone(),
            ..RuntimeConfig::no_embeddings()
        })
        .expect("runtime");
        let mut builder = VerbRegistryBuilder::new();
        builder.with_visible_namespaces(
            visible
                .iter()
                .map(|s| Namespace::parse(s).unwrap())
                .collect(),
        );
        PackRegistry::register_packs(&packs, runtime.clone(), &mut builder).expect("packs");
        let registry = builder.build().expect("registry");
        registry
            .apply_schema_plans_with_map(&Default::default(), runtime.backend())
            .expect("schema");
        runtime.install_edge_rules(registry.all_edge_rules());
        Self { runtime, registry }
    }

    async fn seed(&self, namespace: &str, nodes: Vec<Entity>, edges: Vec<Edge>) {
        let token = self
            .runtime
            .authorize(Namespace::parse(namespace).unwrap())
            .unwrap();
        let written = self
            .runtime
            .entities(&token)
            .unwrap()
            .upsert_entities(nodes)
            .await
            .unwrap();
        assert_eq!(written.failed, 0, "{written:?}");
        let written = self
            .runtime
            .graph(&token)
            .unwrap()
            .upsert_edges(edges)
            .await
            .unwrap();
        assert_eq!(written.failed, 0, "{written:?}");
    }

    async fn read(&self, args: Value) -> Value {
        self.registry
            .dispatch("forms.fields", args)
            .await
            .expect("fields")
    }

    async fn refused(&self, args: Value) -> String {
        self.registry
            .dispatch("forms.fields", args)
            .await
            .expect_err("refused")
            .to_string()
    }
}

fn node(id: u128, namespace: &str, kind: &str, name: &str, properties: Value) -> Entity {
    let mut node = Entity::minimal(
        Uuid::from_u128(id),
        namespace,
        "concept",
        name.to_owned(),
        1,
        1,
    );
    node.entity_type = Some(kind.to_owned());
    node.properties = Some(properties);
    node
}

fn edge(id: u128, namespace: &str, source: u128, relation: EdgeRelation, target: u128) -> Edge {
    let at = chrono::Utc::now();
    Edge {
        id: Uuid::from_u128(id).into(),
        namespace: namespace.to_owned(),
        source_id: Uuid::from_u128(source),
        target_id: Uuid::from_u128(target),
        relation,
        weight: 1.0,
        created_at: at,
        updated_at: at,
        deleted_at: None,
        metadata: None,
        target_backend: None,
    }
}

#[tokio::test]
async fn exact_wordings_keep_spellings_and_never_expand_general_fields() {
    let store = Store::new(&[]);
    let ids = [1_u128, 2, 3, 4, 5, 6];
    let uuid_wording = Uuid::from_u128(55).to_string();
    store
        .seed(
            "local",
            vec![
                node(
                    ids[0],
                    "local",
                    "field",
                    "Shared Name",
                    json!({"aliases":["Shared Name", "shared-name", "SHARED NAME", "  "]}),
                ),
                node(
                    ids[1],
                    "local",
                    "field",
                    "Another",
                    json!({"aliases":["shared name"]}),
                ),
                node(
                    ids[2],
                    "local",
                    "field",
                    "...",
                    json!({"aliases":["", " "]}),
                ),
                node(
                    ids[3],
                    "local",
                    "field",
                    "---",
                    json!({"aliases":["\u{301}"]}),
                ),
                node(ids[4], "local", "field", &uuid_wording, json!({})),
                node(ids[5], "local", "field", "child", json!({})),
            ],
            vec![edge(100, "local", ids[0], EdgeRelation::Contains, ids[5])],
        )
        .await;

    let reply = store.read(json!({"text":"shared name"})).await;
    assert_eq!(reply["count"], 2);
    assert_eq!(reply["fields"][0]["name"], "Another");
    assert_eq!(reply["fields"][0]["matched_by"], "alias");
    assert_eq!(reply["fields"][1]["matched_by"], "name");
    assert_eq!(
        reply["fields"][1]["matched"],
        json!(["Shared Name", "shared-name", "SHARED NAME"])
    );
    let punctuation = store.read(json!({"text":"..."})).await;
    assert_eq!(punctuation["count"], 2);
    assert_eq!(punctuation["fields"][0]["matched"], json!(["..."]));
    assert_eq!(
        punctuation["fields"][1]["matched"],
        json!(["---", "\u{301}"])
    );
    assert_eq!(store.read(json!({"text":uuid_wording})).await["count"], 1);
    assert_eq!(store.read(json!({"text":"absent"})).await["count"], 0);
    for bad in [
        json!({"text":"  "}),
        json!({"text":42}),
        json!({"text":"shared", "without_form":"yes"}),
        json!({"text":"shared", "form":"F", "without_form":true}),
    ] {
        store.refused(bad).await;
    }
}

#[tokio::test]
async fn scopes_follow_only_visible_paths_and_choice_parents() {
    let store = Store::new(&["other"]);
    let c = EdgeRelation::Contains;
    let v = EdgeRelation::VariantOf;
    store
        .seed(
            "local",
            vec![
                node(
                    10,
                    "local",
                    "form",
                    "F",
                    json!({"form_id":"F", "revision":"1"}),
                ),
                node(11, "local", "form_section", "section", json!({})),
                node(12, "local", "form_item", "option", json!({})),
                node(13, "local", "field_value", "yes", json!({})),
                node(14, "local", "field", "first", json!({"aliases":["shared"]})),
                node(
                    15,
                    "local",
                    "field",
                    "hidden binding",
                    json!({"aliases":["shared"]}),
                ),
                node(16, "local", "form_item", "hidden edge", json!({})),
                node(17, "local", "form_rule", "rule", json!({})),
            ],
            vec![
                edge(100, "local", 10, c, 11),
                edge(101, "local", 11, c, 12),
                edge(102, "local", 12, v, 13),
                edge(103, "local", 14, c, 13),
                edge(104, "local", 17, EdgeRelation::DependsOn, 15),
                edge(105, "local", 16, v, 15),
            ],
        )
        .await;
    store
        .seed("hidden", vec![], vec![edge(106, "hidden", 10, c, 16)])
        .await;
    store
        .seed(
            "other",
            vec![
                node(
                    20,
                    "other",
                    "form",
                    "F",
                    json!({"form_id":"F", "revision":"1"}),
                ),
                node(21, "other", "form_item", "item", json!({})),
                node(
                    22,
                    "other",
                    "field",
                    "second",
                    json!({"aliases":["shared"]}),
                ),
            ],
            vec![edge(107, "other", 20, c, 21), edge(108, "other", 21, v, 22)],
        )
        .await;
    let a = store
        .read(json!({"text":"shared", "form":Uuid::from_u128(10).to_string()}))
        .await;
    assert_eq!(a["count"], 1);
    assert_eq!(a["fields"][0]["name"], "first");
    let b = store
        .read(json!({"text":"shared", "form":Uuid::from_u128(20).to_string()}))
        .await;
    assert_eq!(b["count"], 1);
    assert_eq!(b["fields"][0]["name"], "second");
    let loose = store
        .read(json!({"text":"shared", "without_form":true}))
        .await;
    assert_eq!(loose["count"], 1);
    assert_eq!(loose["fields"][0]["name"], "hidden binding");
    assert!(store
        .refused(json!({"text":"shared", "form":"F"}))
        .await
        .contains("several revisions"));
    let missing = store
        .refused(json!({"text":"shared", "form":Uuid::from_u128(999).to_string()}))
        .await;
    assert!(missing.contains("no form has id"));
}

// Must-fail control: remove the byte check and the over-budget unscoped assertion fails.
#[tokio::test]
async fn fields_budget_accepts_exactly_the_boundary_and_refuses_one_byte_over_when_scoped() {
    let store = Store::new(&[]);
    let id = Uuid::from_u128(1).to_string();
    let empty = json!([{"full_id": id, "name":"", "matched_by":"alias", "matched":["shared"]}]);
    let overhead = serde_json::to_vec(&empty).unwrap().len();
    let name = "x".repeat(FIELDS_BUDGET_BYTES - overhead);
    let field = |name: &str| node(1, "local", "field", name, json!({"aliases":["shared"]}));
    store.seed("local", vec![field(&name)], vec![]).await;
    assert_eq!(store.read(json!({"text":"shared"})).await["complete"], true);
    assert_eq!(
        store
            .read(json!({"text":"shared", "without_form":true}))
            .await["complete"],
        true
    );
    store
        .seed("local", vec![field(&(name + "x"))], vec![])
        .await;
    let over = store.read(json!({"text":"shared"})).await;
    assert_eq!(over["complete"], false);
    assert_eq!(over["total"], 1);
    assert_eq!(over["scopes"], json!([{"without_form":true,"count":1}]));
    let error = store
        .registry
        .dispatch(
            "forms.fields",
            json!({"text":"shared", "without_form":true}),
        )
        .await
        .expect_err("scoped budget refusal");
    match error {
        khive_runtime::RuntimeError::Khive(error) => {
            let details = error.details().expect("structured budget details");
            assert_eq!(details.get("reason"), Some("forms_fields_budget_exceeded"));
            assert_eq!(details.get("total"), Some("1"));
            assert_eq!(details.get("budget"), Some("1048576"));
        }
        other => panic!("expected structured refusal: {other}"),
    }
}

// Must-fail control: removing the scopes byte check admits the overlong form row.
#[tokio::test]
async fn scope_bytes_accept_the_boundary_and_keep_without_form_when_one_byte_over() {
    let store = Store::new(&[]);
    let empty_row = json!([
        {"form":Uuid::from_u128(1).to_string(),"form_key":"@1","count":1},
        {"without_form":true,"count":0}
    ]);
    let overhead = serde_json::to_vec(&empty_row).unwrap().len();
    let key = "x".repeat(FIELDS_BUDGET_BYTES - overhead);
    store
        .seed(
            "local",
            vec![
                node(
                    1,
                    "local",
                    "form",
                    "form",
                    json!({"form_id": key, "revision":"1"}),
                ),
                node(2, "local", "form_item", "item", json!({})),
                node(
                    3,
                    "local",
                    "field",
                    &"y".repeat(FIELDS_BUDGET_BYTES),
                    json!({"aliases":["shared"]}),
                ),
            ],
            vec![
                edge(10, "local", 1, EdgeRelation::Contains, 2),
                edge(11, "local", 2, EdgeRelation::VariantOf, 3),
            ],
        )
        .await;
    let exact = store.read(json!({"text":"shared"})).await;
    assert_eq!(exact["complete"], false);
    assert!(exact.get("scopes_truncated").is_none());
    assert_eq!(exact["scopes"].as_array().unwrap().len(), 2);
    assert_eq!(
        serde_json::to_vec(&exact["scopes"]).unwrap().len(),
        FIELDS_BUDGET_BYTES
    );

    store
        .seed(
            "local",
            vec![node(
                1,
                "local",
                "form",
                "form",
                json!({"form_id": format!("{key}x"), "revision":"1"}),
            )],
            vec![],
        )
        .await;
    let reply = store.read(json!({"text":"shared"})).await;
    assert_eq!(reply["complete"], false);
    assert_eq!(reply["scopes_truncated"], 1);
    assert_eq!(reply["scopes"], json!([{"without_form": true, "count": 0}]));
}

// Must-fail control: remove the cap and the 1,001-form length assertion fails.
#[tokio::test]
async fn scope_rows_are_capped_after_sort_and_keep_the_unbound_row() {
    let store = Store::new(&[]);
    let mut nodes = Vec::new();
    let mut edges = Vec::new();
    for i in 0..1001_u128 {
        let field = 10_000 + i;
        nodes.push(node(
            field,
            "local",
            "field",
            &format!("field {i}"),
            json!({"aliases":["shared"]}),
        ));
        if i < 1000 {
            let form = 20_000 + i;
            let item = 30_000 + i;
            nodes.push(node(
                form,
                "local",
                "form",
                "form",
                json!({"form_id":format!("F{i:04}"), "revision":"1"}),
            ));
            nodes.push(node(item, "local", "form_item", "item", json!({})));
            edges.push(edge(
                40_000 + i * 2,
                "local",
                form,
                EdgeRelation::Contains,
                item,
            ));
            edges.push(edge(
                40_001 + i * 2,
                "local",
                item,
                EdgeRelation::VariantOf,
                field,
            ));
        }
    }
    store.seed("local", nodes, edges).await;
    let exact = store.read(json!({"text":"shared"})).await;
    assert_eq!(exact["total"], 1001);
    assert_eq!(exact["scopes"].as_array().unwrap().len(), 1001);
    assert!(exact.get("scopes_truncated").is_none());
    assert_eq!(
        exact["scopes"][1000],
        json!({"without_form":true,"count":1})
    );
    store
        .seed(
            "local",
            vec![
                node(
                    21_000,
                    "local",
                    "form",
                    "form",
                    json!({"form_id":"F1000", "revision":"1"}),
                ),
                node(31_000, "local", "form_item", "item", json!({})),
            ],
            vec![
                edge(42_000, "local", 21_000, EdgeRelation::Contains, 31_000),
                edge(42_001, "local", 31_000, EdgeRelation::VariantOf, 11_000),
            ],
        )
        .await;
    let over = store.read(json!({"text":"shared"})).await;
    assert_eq!(over["scopes"].as_array().unwrap().len(), 1001);
    assert_eq!(over["scopes_truncated"], 1);
    assert_eq!(over["scopes"][0]["form_key"], "F0000@1");
    assert_eq!(over["scopes"][999]["form_key"], "F0999@1");
    assert_eq!(over["scopes"][1000], json!({"without_form":true,"count":0}));
}
