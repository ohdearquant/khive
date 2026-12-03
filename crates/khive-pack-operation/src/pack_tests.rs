//! `document_type_node` and `field_lines` against the forms pack they read: only the forms
//! pack's answer for a node it holds none of means "not loaded"; any other refusal of the read
//! is returned as an error.

use khive_runtime::{
    KhiveRuntime, NamespaceToken, PackRegistry, RequestIdentity, RuntimeConfig, RuntimeError,
    VerbRegistry, VerbRegistryBuilder,
};
use khive_types::{Namespace, Pack};
use serde_json::{json, Value};

use khive_pack_forms as _;
use khive_pack_kg as _;

use super::{document_type_node, field_lines, OperationPack};

const TYPES: &str = "permit-types";
const CERTIFICATE: &str = "zoning-certificate";

struct Store {
    registry: VerbRegistry,
    runtime: KhiveRuntime,
}

impl Store {
    /// An in-memory store with the kg, forms and operation packs, holding one document type.
    async fn new() -> Self {
        let packs = vec![
            "kg".to_owned(),
            "forms".to_owned(),
            OperationPack::NAME.to_owned(),
        ];
        let runtime = KhiveRuntime::new(RuntimeConfig {
            db_path: None,
            packs: packs.clone(),
            actor_id: Some("type-author".to_owned()),
            ..RuntimeConfig::no_embeddings()
        })
        .expect("in-memory runtime without embedding services");
        let mut builder = VerbRegistryBuilder::new();
        builder.with_actor_id(Some("type-author".to_owned()));
        PackRegistry::register_packs(&packs, runtime.clone(), &mut builder)
            .expect("the operation pack and the packs it requires are discovered");
        let registry = builder.build().expect("registry");
        registry
            .apply_schema_plans_with_map(&Default::default(), runtime.backend())
            .expect("pack schema installation");
        runtime.install_edge_rules(registry.all_edge_rules());
        let identity = RequestIdentity {
            namespace: TYPES.to_owned(),
            actor_id: Some("type-author".to_owned()),
            ..Default::default()
        };
        let loaded = registry
            .dispatch_with_identity(
                "forms.load",
                json!({"namespace": TYPES, "document": {
                    "form_id": "ZC-1",
                    "revision": "2030-01",
                    "title": "Zoning certificate",
                    "source": {"url": "https://forms.example/ZC-1.pdf", "sha256": "1".repeat(64)},
                    "document_type": {"id": CERTIFICATE, "name": "Zoning certificate",
                        "origin": "third_party", "issuer_class": "municipality"},
                    "subjects": [{"id": "holder", "kind": "party", "role": "holder"}],
                    "terms": {"kinds": ["party"], "roles": ["holder"]},
                    "fields": [{"name": "parcel number",
                        "definition": "The number a parcel is registered under.", "value_type": "text"}],
                    "items": [{"label": "Parcel", "page": 1, "order": 1, "item_kind": "text",
                        "relation": "states", "about": "holder", "field": "parcel number"}]
                }}),
                Some(identity),
            )
            .await
            .expect("the certificate form loads");
        assert_eq!(loaded["loaded"], true, "{loaded}");
        Self { registry, runtime }
    }

    fn token(&self) -> NamespaceToken {
        self.runtime
            .authorize(Namespace::parse(TYPES).expect("namespace"))
            .expect("token for the type namespace")
    }

    async fn node(&self, namespace: Option<&str>, id: &str) -> Result<Option<Value>, RuntimeError> {
        document_type_node(&self.registry, &self.token(), namespace, id).await
    }

    async fn field(&self, namespace: &str, name: &str) -> Result<Value, RuntimeError> {
        field_lines(&self.registry, &self.token(), namespace, name).await
    }
}

const PARCEL: &str = "parcel number";

#[tokio::test]
async fn a_loaded_document_type_is_read_in_its_namespace_and_the_callers() {
    let store = Store::new().await;
    for namespace in [Some(TYPES), None] {
        let node = store
            .node(namespace, CERTIFICATE)
            .await
            .expect("the read is made")
            .unwrap_or_else(|| panic!("the loaded type is read in {namespace:?}"));
        assert_eq!(node["node"]["type"], "document_type", "{node}");
    }
}

/// The control: a type the forms pack holds no node of, in a namespace it can read, is none.
#[tokio::test]
async fn a_document_type_nobody_loaded_is_none() {
    let store = Store::new().await;
    assert!(store
        .node(Some(TYPES), "no-such-certificate")
        .await
        .expect("the read is made")
        .is_none());
    assert!(store
        .node(Some("other-types"), CERTIFICATE)
        .await
        .expect("the read is made")
        .is_none());
}

#[tokio::test]
async fn a_refused_read_is_an_error_never_a_type_not_loaded() {
    let store = Store::new().await;
    let error = store
        .node(Some("Bad Namespace!!"), CERTIFICATE)
        .await
        .expect_err("a namespace the forms pack cannot parse is not read as an empty one");
    let RuntimeError::Internal(message) = &error else {
        panic!("the refusal is returned as an error naming it: {error:?}");
    };
    assert!(
        message.starts_with(
            "forms.neighbourhood refused the read of document_type:zoning-certificate in Bad Namespace!!: "
        ) && message.contains("invalid namespace"),
        "{message}"
    );
}

#[tokio::test]
async fn a_loaded_field_is_read_with_the_lines_that_state_it() {
    let store = Store::new().await;
    let reply = store.field(TYPES, PARCEL).await.expect("the read is made");
    assert_eq!(reply["node"]["type"], "field", "{reply}");
    assert!(
        reply["stated_by"]
            .as_array()
            .is_some_and(|lines| !lines.is_empty()),
        "the certificate's parcel line states the field: {reply}"
    );
}

/// The control: a field the forms pack holds no node of, in a namespace it can read, is null.
#[tokio::test]
async fn a_field_nobody_loaded_is_null() {
    let store = Store::new().await;
    let missing = store
        .field(TYPES, "no such field")
        .await
        .expect("the read is made");
    assert_eq!(missing, Value::Null);
    let elsewhere = store
        .field("other-types", PARCEL)
        .await
        .expect("the read is made");
    assert_eq!(elsewhere, Value::Null);
}

#[tokio::test]
async fn a_refused_field_read_is_an_error_never_a_field_no_line_states() {
    let store = Store::new().await;
    let error = store
        .field("Bad Namespace!!", PARCEL)
        .await
        .expect_err("a namespace the forms pack cannot parse is not read as an empty one");
    let RuntimeError::Internal(message) = &error else {
        panic!("the refusal is returned as an error naming it: {error:?}");
    };
    assert!(
        message.starts_with(
            "forms.neighbourhood refused the read of field \"parcel number\" in Bad Namespace!!: "
        ) && message.contains("invalid namespace"),
        "{message}"
    );
}

#[tokio::test]
async fn a_name_that_reads_a_node_other_than_a_field_is_an_error() {
    let store = Store::new().await;
    let error = store
        .field(TYPES, "kind:party")
        .await
        .expect_err("a term is not read as a field no line states");
    let RuntimeError::Internal(message) = &error else {
        panic!("the reply is returned as an error naming it: {error:?}");
    };
    assert!(
        message.starts_with(
            "forms.neighbourhood on field \"kind:party\" in permit-types answered a node of type "
        ),
        "{message}"
    );
}
