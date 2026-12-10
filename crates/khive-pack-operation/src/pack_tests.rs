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

use super::forms_reads::{field_lines, untyped_field_lines};
use super::{document_type_node, parse_item, OperationPack, Params, Target};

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

/// An id the forms pack holds no node with stays a refusal for trace and the typed reads
/// (ADR-222 A32.7); only the check of an untyped operation reads it as a field the pack does not
/// hold (A32.6).
#[tokio::test]
async fn an_absent_id_is_refused_except_by_the_untyped_check() {
    let store = Store::new().await;
    let absent = "11111111-1111-4111-8111-111111111111";
    let error = store
        .field(TYPES, absent)
        .await
        .expect_err("an absent id is not read as a field no line states");
    let RuntimeError::Internal(message) = &error else {
        panic!("the refusal is returned as an error naming it: {error:?}");
    };
    assert!(
        message.contains(&format!("no forms node has id {absent}")),
        "{message}"
    );
    let unheld = untyped_field_lines(&store.registry, &store.token(), TYPES, absent)
        .await
        .expect("the read is made");
    assert_eq!(unheld, Value::Null);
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

/// While the type namespace holds a forms replay in progress, the operation pack's read of a
/// field there is refused with the forms pack's refusal, which names the replay, and is never
/// taken as a field no line states; with the replay gone, the same read answers.
#[tokio::test]
async fn an_operation_read_of_forms_is_refused_while_a_replay_is_in_progress() {
    let store = Store::new().await;
    let author = RequestIdentity {
        namespace: TYPES.to_owned(),
        actor_id: Some("type-author".to_owned()),
        ..Default::default()
    };
    let digest = "a".repeat(64);
    let marker = store
        .registry
        .dispatch_with_identity(
            "create",
            json!({"namespace": TYPES, "kind": "concept", "name": "forms replay",
                "entity_type": "forms_replay",
                "properties": {"digest": digest, "units": 3, "written": 1, "state": "replaying"}}),
            Some(author.clone()),
        )
        .await
        .expect("a replay marker is written");
    let marker = marker["id"].as_str().expect("marker id").to_owned();

    let refused = store
        .field(TYPES, PARCEL)
        .await
        .expect_err("the forms read is refused");
    let message = refused.to_string();
    assert!(
        message.contains("forms_replay_in_progress") && message.contains(&digest),
        "{message}"
    );
    assert!(message.contains("1 of 3 units"), "{message}");

    store
        .registry
        .dispatch_with_identity(
            "delete",
            json!({"namespace": TYPES, "id": marker, "hard": true}),
            Some(author.clone()),
        )
        .await
        .expect("the marker is removed");
    let reply = store
        .field(TYPES, PARCEL)
        .await
        .expect("with no replay in progress the field is read");
    assert_eq!(reply["node"]["type"], "field", "{reply}");
}

/// Placement reads the operation's records before the write (ADR-222 A3.6). A record written to
/// the operation in between refuses the write by name, with nothing written; placed again on
/// what the operation then holds, the act is written.
#[tokio::test]
async fn an_act_placed_before_a_record_landed_is_refused_and_written_once_placed_again() {
    let store = Store::new().await;
    let author = RequestIdentity {
        namespace: TYPES.to_owned(),
        actor_id: Some("type-author".to_owned()),
        ..Default::default()
    };
    store
        .registry
        .dispatch_with_identity(
            "operation.define",
            json!({"namespace": TYPES, "document": {"operation_types": [{
                "id": "permit", "version": 1,
                "slots": [{"name": "office", "kind": "party", "role": "holder"}],
                "steps": [
                    {"name": "stamp", "by": "office", "act": "stamp"},
                    {"name": "issue", "by": "office", "act": "issue", "after": ["stamp"], "outcome": true}
                ]
            }]}}),
            Some(author),
        )
        .await
        .expect("the permit type is published");
    let clerk = RequestIdentity {
        namespace: "local".to_owned(),
        actor_id: Some("clerk".to_owned()),
        visible_namespaces: vec![TYPES.to_owned()],
        ..Default::default()
    };
    let opened = store
        .registry
        .dispatch_with_identity(
            "operation.open",
            json!({"type": "permit", "bindings": {"office": {"kind": "party", "key": "clerk"}}}),
            Some(clerk.clone()),
        )
        .await
        .expect("the permit opens");
    let operation = opened["operation_id"]
        .as_str()
        .expect("operation id")
        .to_owned();
    let frontier = || {
        store.registry.dispatch_with_identity(
            "operation.frontier",
            json!({"operation": operation, "as_of": "2100-01-01T00:00:00.000000Z"}),
            Some(clerk.clone()),
        )
    };

    let pack = OperationPack::new(store.runtime.clone());
    let token = store
        .runtime
        .authorize_with_visibility(
            Namespace::parse("local").expect("namespace"),
            vec![Namespace::parse(TYPES).expect("types namespace")],
        )
        .expect("token for the operation's namespace and its types");
    let loaded = pack
        .load(&operation, &token)
        .await
        .expect("an operation of a published type");
    let params = Params::new("operation.record", json!({"operation": operation})).expect("params");
    let stamp = json!({"kind": "act", "key": "s1", "act_type": "stamp", "by": "office"});

    let mut prepared = vec![parse_item(&params, 0, &stamp).expect("the act parses")];
    let placed_at = pack
        .place_acts(&params, &loaded, &mut prepared)
        .await
        .expect("the act is placed");
    // The binding open wrote is record 1.
    assert_eq!(placed_at, Some(2));
    store
        .registry
        .dispatch_with_identity(
            "operation.record",
            json!({"operation": operation, "items": [
                {"kind": "fact", "key": "f1", "field": "town", "value": "A"}
            ]}),
            Some(clerk.clone()),
        )
        .await
        .expect("a fact lands between placement and the write");
    let refused = pack
        .append(&params, &operation, prepared, &token, placed_at)
        .await
        .expect_err("the act was placed on records the operation has since gained");
    assert!(
        refused.to_string().contains("act_placement_stale"),
        "{refused}"
    );
    let read = frontier().await.expect("frontier");
    assert_eq!(read["records_applied"], 2, "{read}");

    let mut prepared = vec![parse_item(&params, 0, &stamp).expect("the act parses")];
    let placed_at = pack
        .place_acts(&params, &loaded, &mut prepared)
        .await
        .expect("the act is placed again");
    assert_eq!(placed_at, Some(3));
    let written = pack
        .append(&params, &operation, prepared, &token, placed_at)
        .await
        .expect("nothing landed in between");
    assert_eq!(
        written["recorded"][0]["steps"],
        json!(["stamp"]),
        "{written}"
    );
    let read = frontier().await.expect("frontier");
    assert_eq!(read["records_applied"], 3, "{read}");
}

/// A write that read the operation with no type, when a typing record lands before its unit
/// opens (ADR-222 A15.9): the unit refuses the write by name with nothing written, and the
/// frontier reads the typed operation as it was.
#[tokio::test]
async fn a_write_that_read_no_type_is_refused_once_a_typing_record_lands() {
    let store = Store::new().await;
    let who = |namespace: &str, actor: &str| RequestIdentity {
        namespace: namespace.to_owned(),
        actor_id: Some(actor.to_owned()),
        visible_namespaces: vec![TYPES.to_owned()],
        ..Default::default()
    };
    let call = |identity: RequestIdentity, verb: &'static str, params: Value| {
        let registry = &store.registry;
        async move {
            registry
                .dispatch_with_identity(verb, params, Some(identity))
                .await
                .unwrap_or_else(|error| panic!("{verb}: {error}"))
        }
    };
    let (author, clerk, auditor) = (
        who(TYPES, "type-author"),
        who("local", "clerk"),
        who("local", "auditor-1"),
    );
    call(
        clerk.clone(),
        "forms.load",
        json!({"document": {
            "form_id": "TERMS", "revision": "r1", "title": "Terms",
            "source": {"url": "https://forms.example/terms.pdf", "sha256": "2".repeat(64)},
            "terms": {"kinds": ["party"], "roles": ["holder"]}, "fields": [], "items": []}}),
    )
    .await;
    call(
        author,
        "operation.define",
        json!({"namespace": TYPES, "document": {"operation_types": [{
            "id": "permit", "version": 1,
            "slots": [{"name": "office", "kind": "party", "role": "holder"}],
            "steps": [{"name": "issue", "by": "office", "outcome": true}],
            "approvers": {"slot:office": ["auditor"], "outcome": ["auditor"]}
        }]}}),
    )
    .await;
    call(
        clerk.clone(),
        "operation.define",
        json!({"document": {"approver_list": {"version": 1,
            "approvers": [{"actor": "auditor-1", "roles": ["auditor"]}]}}}),
    )
    .await;
    let contract = call(
        auditor.clone(),
        "operation.contract",
        json!({"type": "permit", "version": 1, "type_namespace": TYPES}),
    )
    .await;
    for part in contract["parts"].as_array().expect("parts") {
        call(
            auditor.clone(),
            "operation.approve",
            json!({"type": "permit", "version": 1, "type_namespace": TYPES,
                "part": part["part"], "part_digest": part["digest"], "role": "auditor"}),
        )
        .await;
    }
    let opened = call(clerk.clone(), "operation.open", json!({})).await;
    let operation = opened["operation_id"]
        .as_str()
        .expect("operation id")
        .to_owned();

    let pack = OperationPack::new(store.runtime.clone());
    let token = store
        .runtime
        .authorize(Namespace::parse("local").expect("namespace"))
        .expect("token for the operation's namespace");
    // A reads the operation with no type and checks its binding against that read.
    let read = pack
        .load_target(&operation, &token)
        .await
        .expect("the operation");
    assert!(matches!(read, Target::Untyped { .. }));
    let params = Params::new("operation.record", json!({"operation": operation})).expect("params");
    let binding = json!({"kind": "binding", "key": "bind-a", "slot": "me",
        "identity": {"kind": "party", "key": "c1"}, "role": "holder"});
    let item = parse_item(&params, 0, &binding).expect("the binding parses");
    // The typing record lands before A's unit opens.
    call(
        clerk.clone(),
        "operation.record",
        json!({"operation": operation, "items": [{"kind": "typing", "key": "type-it",
            "type": "permit", "version": 1, "type_namespace": TYPES}]}),
    )
    .await;
    let frontier = || {
        call(
            clerk.clone(),
            "operation.frontier",
            json!({"operation": operation, "as_of": "2100-01-01T00:00:00.000000Z"}),
        )
    };
    let before = frontier().await;
    let refused = pack
        .append_to(&params, &read, vec![item], &token, None)
        .await
        .expect_err("the binding was checked on the operation with no type");
    assert!(refused.to_string().contains("operation_typed"), "{refused}");
    assert_eq!(frontier().await, before);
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

/// The bounds a records document is held to are written out in the descriptions of the two
/// verbs that enforce them, so a change to a bound that leaves the text behind fails here.
#[test]
fn the_records_verbs_state_the_document_bounds_they_enforce() {
    use super::records::{
        MAX_DOCUMENT_OPERATIONS, MAX_DOCUMENT_PAYLOAD_BYTES, MAX_DOCUMENT_RECORDS,
    };
    let bound = format!(
        "A document over {MAX_DOCUMENT_OPERATIONS} operations, {MAX_DOCUMENT_RECORDS} records or {MAX_DOCUMENT_PAYLOAD_BYTES} bytes of payload is refused"
    );
    for verb in ["operation.export_records", "operation.import_records"] {
        let handler = super::OPERATION_HANDLERS
            .iter()
            .find(|handler| handler.name == verb)
            .unwrap_or_else(|| panic!("{verb} is a handler of the pack"));
        assert!(
            handler.description.contains(&bound),
            "{verb} states \"{bound}\": {}",
            handler.description
        );
    }
}

#[test]
fn help_describes_the_untyped_frontier_and_check() {
    let help = |name| {
        super::OPERATION_HANDLERS
            .iter()
            .find(|handler| handler.name == name)
            .expect("handler")
            .description
    };
    let open = help("operation.open");
    assert!(open.contains("operation.frontier reads its recorded and named forms"));
    assert!(open.contains("operation.check reports facts on fields Forms has not loaded"));
    let frontier = help("operation.frontier");
    assert!(frontier.contains("additional forms named in forms"));
    assert!(frontier.contains("operation.check also reports facts on unloaded fields"));
    assert!(help("operation.check").contains("type_checks is not_assessed"));
    assert!(super::OPERATION_HANDLERS
        .iter()
        .find(|handler| handler.name == "operation.frontier")
        .unwrap()
        .params
        .iter()
        .any(|parameter| parameter.name == "forms"));
}

#[test]
fn untyped_check_rejects_malformed_field_replies() {
    let id = "11111111-1111-4111-8111-111111111111";
    let valid = json!({"node":{"id":id,"type":"field","name":"parcel"}, "field":{"id":id,"name":"parcel","aliases":[]}});
    assert!(super::validate_check_field(&Value::Null, "parcel", "local").is_ok());
    assert!(super::validate_check_field(&valid, "parcel", "local").is_ok());
    for invalid in [
        json!({"node":{"id":id,"type":"field","name":"parcel"}, "field":{}}),
        json!({"node":{"id":id,"type":"field","name":"parcel"}, "field":{"id":id,"name":"other","aliases":[]}}),
        json!({"node":{"id":id,"type":"field","name":"parcel"}, "field":{"id":id,"name":"parcel","aliases":[1]}}),
    ] {
        let error = super::validate_check_field(&invalid, "parcel", "local").unwrap_err();
        assert!(error.to_string().contains("malformed field"), "{error}");
    }
}
