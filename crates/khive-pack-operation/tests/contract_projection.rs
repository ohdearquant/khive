use std::collections::BTreeMap;

use khive_pack_operation::OperationPack;
use khive_runtime::{
    KhiveRuntime, Namespace, NamespaceToken, PackRegistry, RequestIdentity, RuntimeConfig,
    VerbRegistry, VerbRegistryBuilder,
};
use khive_storage::{SqlStatement, SqlValue};
use khive_types::Pack;
use serde_json::{json, Value};

use khive_pack_forms as _;
use khive_pack_kg as _;

const TYPES: &str = "projection-types";

fn simple(id: &str, version: i64) -> Value {
    json!({"operation_types":[{"id":id,"version":version,
        "slots":[{"name":"office"}],
        "steps":[{"name":"issue","by":"office","outcome":true}]}]})
}

struct Store {
    runtime: KhiveRuntime,
    registry: VerbRegistry,
}

impl Store {
    fn new() -> Self {
        let packs = vec!["kg".into(), "forms".into(), OperationPack::NAME.into()];
        let runtime = KhiveRuntime::new(RuntimeConfig {
            db_path: None,
            packs: packs.clone(),
            actor_id: Some("projector".into()),
            ..RuntimeConfig::no_embeddings()
        })
        .unwrap();
        let mut builder = VerbRegistryBuilder::new();
        builder.with_actor_id(Some("projector".into()));
        PackRegistry::register_packs(&packs, runtime.clone(), &mut builder).unwrap();
        let registry = builder.build().unwrap();
        registry
            .apply_schema_plans_with_map(&Default::default(), runtime.backend())
            .unwrap();
        runtime.install_edge_rules(registry.all_edge_rules());
        // Snapshots include the real KG stores even when a case publishes no graph data.
        let token = runtime.authorize(Namespace::local()).unwrap();
        runtime.entities(&token).expect("entity snapshot schema");
        runtime.graph(&token).expect("graph snapshot schema");
        runtime.notes(&token).expect("note snapshot schema");
        Self { runtime, registry }
    }

    fn token(&self, primary: &str, visible: &[&str]) -> NamespaceToken {
        self.runtime
            .authorize_with_visibility(
                Namespace::parse(primary).unwrap(),
                visible
                    .iter()
                    .map(|name| Namespace::parse(name).unwrap())
                    .collect(),
            )
            .unwrap()
    }

    async fn call(&self, namespace: &str, verb: &str, params: Value) -> Value {
        self.registry
            .dispatch_with_identity(
                verb,
                params.clone(),
                Some(RequestIdentity {
                    namespace: namespace.into(),
                    actor_id: Some("author".into()),
                    visible_namespaces: vec![TYPES.into()],
                    ..Default::default()
                }),
            )
            .await
            .unwrap_or_else(|error| panic!("{verb} {params}: {error}"))
    }

    async fn define(&self, namespace: &str, document: Value) {
        self.call(
            namespace,
            "operation.define",
            json!({"namespace":namespace,"document":document}),
        )
        .await;
    }

    async fn project(&self, id: &str, version: i64) -> Value {
        OperationPack::new(self.runtime.clone())
            .project_contract(id, version, Some(TYPES), &self.token("local", &[TYPES]))
            .await
            .unwrap()
    }

    async fn stored(&self, id: &str, version: i64) -> (Value, String) {
        let mut reader = self.runtime.sql().reader().await.unwrap();
        let row = reader.query_row(SqlStatement::new(
            "SELECT definition_bytes, digest FROM operation_definitions WHERE namespace = ?1 AND definition_id = ?2 AND version = ?3",
            vec![SqlValue::Text(TYPES.into()), SqlValue::Text(id.into()), SqlValue::Integer(version)],
        )).await.unwrap().unwrap();
        let Some(SqlValue::Blob(bytes)) = row.get("definition_bytes") else {
            panic!("stored definition must contain bytes");
        };
        (
            serde_json::from_slice(bytes).unwrap(),
            row.text("digest").unwrap().into(),
        )
    }

    async fn insert_raw(&self, id: &str, kind: &str, bytes: Vec<u8>, held_digest: Option<String>) {
        let held_digest =
            held_digest.unwrap_or_else(|| format!("blake3:{}", blake3::hash(&bytes).to_hex()));
        let mut writer = self.runtime.sql().writer().await.unwrap();
        writer.execute(SqlStatement::new(
            "INSERT INTO operation_definitions (namespace, definition_id, version, kind, digest, definition_bytes, source_bytes, created_at_us) VALUES (?1, ?2, 1, ?3, ?4, ?5, '{}', 0)",
            vec![SqlValue::Text(TYPES.into()), SqlValue::Text(id.into()), SqlValue::Text(kind.into()), SqlValue::Text(held_digest), SqlValue::Blob(bytes)],
        )).await.unwrap();
    }

    async fn snapshot(&self) -> BTreeMap<String, Value> {
        let mut reader = self.runtime.sql().reader().await.unwrap();
        let mut snapshot = BTreeMap::new();
        for (table, order) in [
            ("operation_definitions", "namespace, definition_id, version"),
            ("operations", "operation_id"),
            ("operation_records", "operation_id, sequence"),
            ("entities", "id"),
            ("graph_edges", "id"),
            ("notes", "id"),
        ] {
            let rows = reader
                .query_all(SqlStatement::new(
                    format!("SELECT * FROM {table} ORDER BY {order}"),
                    vec![],
                ))
                .await
                .unwrap();
            snapshot.insert(table.into(), serde_json::to_value(rows).unwrap());
        }
        snapshot
    }

    async fn fields(&self) {
        self.call(TYPES,"forms.load",json!({"namespace":TYPES,"document":{
            "form_id":"PROJECTION","revision":"r1","title":"Projection fields",
            "source":{"url":"https://forms.example/projection.pdf","sha256":"1".repeat(64)},
            "fields":[
                {"name":"parcel","definition":"The parcel number.","value_type":"text"},
                {"name":"enabled","definition":"The permission state.","value_type":"text"}
            ],
            "items":[
                {"label":"Parcel","page":1,"order":1,"item_kind":"text","relation":"states","field":"parcel"},
                {"label":"Enabled","page":1,"order":2,"item_kind":"text","relation":"states","field":"enabled"}
            ]
        }})).await;
    }
}

#[tokio::test]
async fn projection_orders_derived_and_declared_edges_and_retains_complete_compiled_semantics() {
    let store = Store::new();
    store.fields().await;
    store
        .define(
            TYPES,
            json!({"step_types":[{"id":"capture","version":1,
        "by":"office","via":"carrier","act":"read-parcel",
        "produces":[{"field":"parcel","class":"stated"}]}]}),
        )
        .await;
    let document = json!({"operation_types":[{"id":"permit","version":1,
        "slots":[{"name":"office"},{"name":"carrier","required":false}],
        "steps":[
            {"name":"finish","by":"office","via":"carrier","after":["tie-a"],
                "requires":[{"field":"parcel","value_type":"text"}],"outcome":true},
            {"name":"tie-a","by":"office"},
            {"name":"produce","step_type":{"id":"capture","version":1}},
            {"name":"tie-b","by":"office"}
        ],
        "status_words":["approved","returned"],
        "checks":[{"name":"review","results":["approved","returned"]}],
        "conditions":[{"name":"allowed","holds":[{"fact":{"field":"enabled","equals":"yes"}}]}],
        "requirements":[{"name":"permission","level":"hard","resolved_by":"office",
            "holds":[{"condition":{"name":"allowed"}}],"max_age":{"enabled":"P1D"}}],
        "rules":[{"step":"finish","action":"require","requirement":"permission","citation":"permission required"}],
        "variants":[{"name":"extra","when":[{"fact":{"field":"enabled","equals":"yes"}}],"steps":["tie-b"]}],
        "reopens":{"returned":["finish"]}
    }]});
    store.define(TYPES, document).await;
    let (compiled, digest) = store.stored("permit", 1).await;
    let before = store.snapshot().await;
    let view = store.project("permit", 1).await;
    let names: Vec<_> = view["steps"]
        .as_array()
        .unwrap()
        .iter()
        .map(|step| step["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["tie-a", "produce", "finish", "tie-b"]);
    assert_eq!(view["steps"][2]["after"], json!(["tie-a"]));
    assert_eq!(view["steps"][2]["derived_after"], json!(["produce"]));
    assert_eq!(view["steps"][1]["definition"]["via"], "carrier");
    assert_eq!(view["steps"][2]["definition"]["via"], "carrier");
    assert_eq!(view["outcome"], "finish");
    assert_eq!(view["digest"], digest);
    assert_eq!(view["namespace"], TYPES);
    for (key, value) in compiled.as_object().unwrap() {
        if key != "steps" {
            assert_eq!(&view[key], value, "compiled member {key}");
        }
    }
    assert_eq!(view["rules"][0]["requirement"], "permission");
    assert_eq!(view["conditions"][0]["name"], "allowed");
    assert_eq!(view["requirements"][0]["max_age"]["enabled"], "P1D");
    for reference in compiled["steps"].as_array().unwrap() {
        let expanded = view["steps"]
            .as_array()
            .unwrap()
            .iter()
            .find(|step| step["name"] == reference["name"])
            .unwrap();
        for (key, value) in reference.as_object().unwrap() {
            assert_eq!(&expanded[key], value);
        }
        let pin = &reference["step_type"];
        let (body, _) = store
            .stored(
                pin["id"].as_str().unwrap(),
                pin["version"].as_i64().unwrap(),
            )
            .await;
        assert_eq!(expanded["definition"], body);
    }
    let repeated = store.project("permit", 1).await;
    assert_eq!(
        serde_json::to_vec(&repeated).unwrap(),
        serde_json::to_vec(&view).unwrap()
    );
    assert_eq!(store.snapshot().await, before);
}

#[tokio::test]
async fn own_namespace_projection_succeeds_while_open_keeps_its_existing_refusal() {
    let store = Store::new();
    store.define(TYPES, simple("permit", 1)).await;
    let token = store.token(TYPES, &[]);
    let pack = OperationPack::new(store.runtime.clone());
    let view = pack
        .project_contract("permit", 1, None, &token)
        .await
        .unwrap();
    assert_eq!(view["namespace"], TYPES);
    let error = store
        .registry
        .dispatch_with_identity(
            "operation.open",
            json!({"namespace":TYPES,"type":"permit","version":1}),
            Some(RequestIdentity {
                namespace: TYPES.into(),
                actor_id: Some("reader".into()),
                ..Default::default()
            }),
        )
        .await
        .unwrap_err();
    assert!(
        error.to_string().contains("instance_in_type_namespace"),
        "{error}"
    );
    let hidden = store.token("hidden-reader", &[]);
    let error = pack
        .project_contract("permit", 1, None, &hidden)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("type_not_found"), "{error}");
    assert!(!error.to_string().contains(TYPES), "{error}");
    let error = pack
        .project_contract("permit", 1, Some(TYPES), &hidden)
        .await
        .unwrap_err();
    assert!(
        error.to_string().contains("type_namespace_not_visible"),
        "{error}"
    );
    assert_eq!(
        pack.project_contract("permit", 1, None, &store.token("reader", &[TYPES]))
            .await
            .unwrap(),
        view
    );
}

#[tokio::test]
async fn ambiguous_visible_types_require_a_namespace_and_exact_version_is_never_replaced_by_latest()
{
    let store = Store::new();
    store.define(TYPES, simple("permit", 1)).await;
    store.define("other-types", simple("permit", 1)).await;
    store.define(TYPES, simple("permit", 2)).await;
    let pack = OperationPack::new(store.runtime.clone());
    let token = store.token("reader", &[TYPES, "other-types"]);
    let error = pack
        .project_contract("permit", 1, None, &token)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("ambiguous_type"), "{error}");
    assert_eq!(
        pack.project_contract("permit", 1, Some(TYPES), &token)
            .await
            .unwrap()["version"],
        1
    );
    assert_eq!(
        pack.project_contract("permit", 1, Some("other-types"), &token)
            .await
            .unwrap()["namespace"],
        "other-types"
    );
    let error = pack
        .project_contract("permit", 3, Some(TYPES), &token)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("type_not_found"), "{error}");
}

#[tokio::test]
async fn later_step_and_operation_publications_leave_the_old_pinned_projection_identical() {
    let store = Store::new();
    store
        .define(
            TYPES,
            json!({"step_types":[{"id":"issue","version":1,"by":"office","act":"old-act"}]}),
        )
        .await;
    let mut document = simple("permit", 1);
    document["operation_types"][0]["steps"] =
        json!([{"name":"issue","step_type":{"id":"issue","version":1},"outcome":true}]);
    store.define(TYPES, document.clone()).await;
    let first = store.project("permit", 1).await;
    store
        .define(
            TYPES,
            json!({"step_types":[{"id":"issue","version":2,"by":"office","act":"new-act"}]}),
        )
        .await;
    assert_eq!(store.project("permit", 1).await, first);
    document["operation_types"][0]["version"] = json!(2);
    document["operation_types"][0]["steps"][0]["step_type"]["version"] = json!(2);
    store.define(TYPES, document).await;
    let second = store.project("permit", 2).await;
    assert_eq!(first["steps"][0]["definition"]["act"], "old-act");
    assert_eq!(second["steps"][0]["definition"]["act"], "new-act");
    assert_ne!(first["digest"], second["digest"]);
    assert_eq!(store.project("permit", 1).await, first);
}

#[tokio::test]
async fn missing_mismatched_and_malformed_pins_refuse_without_partial_projection_or_writes() {
    let store = Store::new();
    store.define(TYPES, simple("good", 1)).await;
    let (good, _) = store.stored("good", 1).await;
    let valid = store.project("good", 1).await;
    for (id, problem) in [
        ("missing", 0),
        ("wrong-digest", 1),
        ("malformed", 2),
        ("wrong-identity", 3),
        ("bad-order", 4),
    ] {
        let mut value = good.clone();
        value["id"] = json!(id);
        match problem {
            0 => value["steps"][0]["step_type"]["id"] = json!("not-published"),
            1 => {
                value["steps"][0]["step_type"]["digest"] =
                    json!(format!("blake3:{}", "0".repeat(64)))
            }
            2 | 3 => {
                let bytes = if problem == 2 {
                    b"not json".to_vec()
                } else {
                    let (mut body, _) = store.stored("good/issue", 1).await;
                    body["id"] = json!("another-body-id");
                    serde_json::to_vec(&body).unwrap()
                };
                let digest = format!("blake3:{}", blake3::hash(&bytes).to_hex());
                store.insert_raw(id, "step_type", bytes, None).await;
                value["id"] = json!(format!("{id}-type"));
                value["steps"][0]["step_type"] = json!({"id":id,"version":1,"digest":digest});
            }
            4 => value["steps"][0]["after"] = json!(["absent-step"]),
            _ => unreachable!(),
        }
        let type_id = value["id"].as_str().unwrap().to_owned();
        store
            .insert_raw(
                &type_id,
                "operation_type",
                serde_json::to_vec(&value).unwrap(),
                None,
            )
            .await;
        let before = store.snapshot().await;
        let error = OperationPack::new(store.runtime.clone())
            .project_contract(&type_id, 1, Some(TYPES), &store.token("reader", &[TYPES]))
            .await
            .unwrap_err();
        let expected = match problem {
            0 => "is missing",
            1 => "definition_digest_mismatch",
            2 => "step type malformed",
            3 => "identity does not match",
            4 => "unknown predecessor",
            _ => unreachable!(),
        };
        assert!(error.to_string().contains(expected), "{id}: {error}");
        assert_eq!(store.snapshot().await, before);
    }
    assert_eq!(store.project("good", 1).await, valid);
}

#[tokio::test]
async fn invalid_selectors_and_corrupt_operation_bytes_refuse_without_writes() {
    let store = Store::new();
    store.define(TYPES, simple("good", 1)).await;
    let (mut bad, _) = store.stored("good", 1).await;
    bad["id"] = json!("bad-digest");
    store
        .insert_raw(
            "bad-digest",
            "operation_type",
            serde_json::to_vec(&bad).unwrap(),
            Some(format!("blake3:{}", "0".repeat(64))),
        )
        .await;
    store
        .insert_raw("invalid-json", "operation_type", b"{".to_vec(), None)
        .await;
    let before = store.snapshot().await;
    let pack = OperationPack::new(store.runtime.clone());
    let token = store.token("reader", &[TYPES]);
    for (id, version, namespace, expected) in [
        ("", 1, Some(TYPES), "type must not be empty"),
        ("good", 0, Some(TYPES), "version must be 1 or more"),
        ("good", -1, Some(TYPES), "version must be 1 or more"),
        ("good", 1, Some(""), "type_namespace must not be empty"),
        ("bad-digest", 1, Some(TYPES), "definition_digest_mismatch"),
        (
            "invalid-json",
            1,
            Some(TYPES),
            "operation type invalid-json",
        ),
    ] {
        let error = pack
            .project_contract(id, version, namespace, &token)
            .await
            .unwrap_err();
        assert!(error.to_string().contains(expected), "{error}");
    }
    assert_eq!(store.snapshot().await, before);
    assert_eq!(store.project("good", 1).await["outcome"], "issue");
    let public = store
        .registry
        .dispatch("verbs", json!({"pack":"operation"}))
        .await
        .unwrap();
    assert!(!public.to_string().contains("operation.project_contract"));
}
