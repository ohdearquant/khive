//! `operation.open`, `operation.record` and `operation.import_records` as declared verbs (ADR-007,
//! declared verbs): called with a namespace named, each writes that namespace alone and reads the
//! caller's default read set beside it. Run against an in-memory store with the joint filing of the
//! acceptance cases.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use khive_pack_operation::OperationPack;
use khive_runtime::{
    AllowAllGate, Gate, GateDecision, GateError, GateRequest, KhiveRuntime, PackRegistry,
    RequestIdentity, RuntimeConfig, RuntimeError, VerbRegistry, VerbRegistryBuilder,
};
use khive_storage::SqlStatement;
use khive_types::Pack;
use serde_json::{json, Value};

use khive_pack_forms as _;
use khive_pack_kg as _;

const TYPES: &str = "filing-types";
const OTHER_TYPES: &str = "filing-types-2";
const PREPARER: &str = "preparer-1";
const OFFICE: &str = "office-2";
const SECOND_OFFICE: &str = "office-3";

const OFFICE_OWNER: &str = "office-owner";
const DECLARED_DENIAL: &str = "declared requests are refused";
const OFFICE_DENIAL: &str = "actor may not write this office";

#[derive(Debug, Default, Clone, Copy)]
enum Policy {
    #[default]
    Allow,
    RefuseDeclared,
    OfficeOwner,
}

/// Keeps the verb, the namespace and the declared flag of every request the gate is asked about.
#[derive(Debug, Default)]
struct Seen {
    requests: Mutex<Vec<(String, String, bool)>>,
    policy: Mutex<Policy>,
}

impl Seen {
    fn take(&self) -> Vec<(String, String, bool)> {
        std::mem::take(&mut *self.requests.lock().expect("seen"))
    }
}

impl Gate for Seen {
    fn check(&self, request: &GateRequest) -> Result<GateDecision, GateError> {
        self.requests.lock().expect("seen").push((
            request.verb.to_string(),
            request.namespace.as_str().to_owned(),
            request.context.declared_default_read,
        ));
        match *self.policy.lock().expect("policy") {
            Policy::RefuseDeclared if request.context.declared_default_read => {
                Ok(GateDecision::deny(DECLARED_DENIAL))
            }
            Policy::OfficeOwner
                if request.namespace.as_str() == OFFICE
                    && request.actor.binding_id() != Some(OFFICE_OWNER)
                    && matches!(
                        request.verb.as_str(),
                        "operation.open" | "operation.record" | "operation.import_records"
                    ) =>
            {
                Ok(GateDecision::deny(OFFICE_DENIAL))
            }
            _ => AllowAllGate.check(request),
        }
    }
}

/// A caller: its actor, the namespace it names if any, and its default read set.
struct Caller {
    actor: &'static str,
    named: Option<&'static str>,
    visible: &'static [&'static str],
}

impl Caller {
    fn identity(&self) -> RequestIdentity {
        RequestIdentity {
            namespace: self.named.unwrap_or("local").to_owned(),
            actor_id: Some(self.actor.to_owned()),
            visible_namespaces: self.visible.iter().map(|ns| (*ns).to_owned()).collect(),
            owned_namespaces: self.named.iter().map(|ns| (*ns).to_owned()).collect(),
            ..Default::default()
        }
    }
}

fn author(namespace: &'static str) -> Caller {
    Caller {
        actor: "type-author",
        named: Some(namespace),
        visible: &[],
    }
}

/// Names the office's namespace and reads the types by default.
fn office() -> Caller {
    Caller {
        actor: PREPARER,
        named: Some(OFFICE),
        visible: &[TYPES],
    }
}

/// The same actor naming no namespace.
fn office_unnamed() -> Caller {
    Caller {
        actor: PREPARER,
        named: None,
        visible: &[TYPES],
    }
}

/// Names the office's namespace and does not read the types.
fn outsider() -> Caller {
    Caller {
        actor: PREPARER,
        named: Some(OFFICE),
        visible: &[],
    }
}

/// Names a second office's namespace and reads the types by default.
fn second_office() -> Caller {
    Caller {
        actor: "clerk-2",
        named: Some(SECOND_OFFICE),
        visible: &[TYPES],
    }
}

/// Names the office's namespace and reads both type namespaces.
fn reader_of_both() -> Caller {
    Caller {
        actor: PREPARER,
        named: Some(OFFICE),
        visible: &[TYPES, OTHER_TYPES],
    }
}

struct Store {
    registry: VerbRegistry,
    runtime: KhiveRuntime,
    seen: Arc<Seen>,
}

impl Store {
    fn new() -> Self {
        let packs = vec![
            "kg".to_owned(),
            "forms".to_owned(),
            OperationPack::NAME.to_owned(),
        ];
        let runtime = KhiveRuntime::new(RuntimeConfig {
            db_path: None,
            packs: packs.clone(),
            actor_id: Some(PREPARER.to_owned()),
            ..RuntimeConfig::no_embeddings()
        })
        .expect("in-memory runtime without embedding services");
        let seen = Arc::new(Seen::default());
        let mut builder = VerbRegistryBuilder::new();
        builder.with_actor_id(Some(PREPARER.to_owned()));
        builder.with_gate(seen.clone());
        PackRegistry::register_packs(&packs, runtime.clone(), &mut builder)
            .expect("the operation pack and the packs it requires are discovered");
        let registry = builder.build().expect("registry");
        registry
            .apply_schema_plans_with_map(&Default::default(), runtime.backend())
            .expect("pack schema installation");
        runtime.install_edge_rules(registry.all_edge_rules());
        Self {
            registry,
            runtime,
            seen,
        }
    }

    async fn dispatch(&self, caller: &Caller, verb: &str, params: Value) -> Result<Value, String> {
        self.dispatch_result(caller, verb, params)
            .await
            .map_err(|error| error.to_string())
    }

    async fn dispatch_result(
        &self,
        caller: &Caller,
        verb: &str,
        mut params: Value,
    ) -> Result<Value, RuntimeError> {
        if let (Some(namespace), Value::Object(map)) = (caller.named, &mut params) {
            map.insert("namespace".to_owned(), json!(namespace));
        }
        self.registry
            .dispatch_with_identity(verb, params, Some(caller.identity()))
            .await
    }

    async fn call(&self, caller: &Caller, verb: &str, params: Value) -> Value {
        self.dispatch(caller, verb, params.clone())
            .await
            .unwrap_or_else(|e| panic!("{verb} {params}: {e}"))
    }

    async fn refused(&self, caller: &Caller, verb: &str, params: Value) -> String {
        match self.dispatch(caller, verb, params.clone()).await {
            Ok(reply) => panic!("{verb} {params} was accepted: {reply}"),
            Err(error) => error,
        }
    }

    async fn define(&self, namespace: &'static str) {
        let document: Value =
            serde_json::from_str(include_str!("fixtures/joint-filing.json")).expect("fixture");
        self.call(
            &author(namespace),
            "operation.define",
            json!({"document": document}),
        )
        .await;
    }

    /// Rows per table and namespace: types, operations, and records by their operation's namespace.
    async fn rows(&self) -> BTreeMap<(String, String), i64> {
        let mut reader = self.runtime.sql().reader().await.expect("sql reader");
        let mut counts = BTreeMap::new();
        for (table, sql) in [
            (
                "definitions",
                "SELECT namespace, COUNT(*) AS count FROM operation_definitions GROUP BY namespace",
            ),
            (
                "operations",
                "SELECT namespace, COUNT(*) AS count FROM operations GROUP BY namespace",
            ),
            (
                "records",
                "SELECT o.namespace AS namespace, COUNT(*) AS count FROM operation_records r \
                 JOIN operations o ON o.operation_id = r.operation_id GROUP BY o.namespace",
            ),
        ] {
            let rows = reader
                .query_all(SqlStatement::new(sql, vec![]))
                .await
                .unwrap_or_else(|e| panic!("{sql}: {e}"));
            for row in rows {
                counts.insert(
                    (
                        table.to_owned(),
                        row.text("namespace").expect("namespace").to_owned(),
                    ),
                    row.i64("count").expect("count"),
                );
            }
        }
        counts
    }
}

fn opening() -> Value {
    json!({
        "type": "joint-filing",
        "bindings": {"preparer": {"kind": "person", "key": PREPARER}},
    })
}

/// The namespaces whose row count differs between two reads, each with its table.
fn changed(
    before: &BTreeMap<(String, String), i64>,
    after: &BTreeMap<(String, String), i64>,
) -> Vec<(String, String)> {
    after
        .iter()
        .filter(|(key, count)| before.get(*key) != Some(*count))
        .map(|(key, _)| key.clone())
        .chain(
            before
                .keys()
                .filter(|key| !after.contains_key(*key))
                .cloned(),
        )
        .collect()
}

// Arm (i): a type published only in a namespace outside the caller's default read set is not
// found, and the refusal names nothing of that namespace.
#[tokio::test]
async fn a_named_call_reads_nothing_outside_the_default_read_set() {
    let store = Store::new();
    store.define(TYPES).await;
    let before = store.rows().await;
    let refused = store
        .refused(&outsider(), "operation.open", opening())
        .await;
    assert!(refused.contains("type_not_found"), "{refused}");
    assert!(refused.contains(OFFICE), "{refused}");
    assert!(!refused.contains(TYPES), "{refused}");
    assert_eq!(store.rows().await, before);
}

// Arm (iii) and the fields copied: a named open finds the type in the default read set, writes
// its rows into the named namespace alone, and pins the type's namespace, id, version and digest.
#[tokio::test]
async fn a_named_open_writes_the_named_namespace_alone() {
    let store = Store::new();
    store.define(TYPES).await;
    let before = store.rows().await;
    store.seen.take();
    let opened = store.call(&office(), "operation.open", opening()).await;
    assert_eq!(opened["namespace"], OFFICE, "{opened}");
    assert_eq!(opened["type"]["namespace"], TYPES, "{opened}");
    assert_eq!(opened["type"]["id"], "joint-filing", "{opened}");
    assert_eq!(opened["type"]["version"], 1, "{opened}");
    assert!(opened["type"]["digest"].is_string(), "{opened}");
    let after = store.rows().await;
    assert_eq!(
        changed(&before, &after),
        vec![
            ("operations".to_owned(), OFFICE.to_owned()),
            ("records".to_owned(), OFFICE.to_owned()),
        ],
        "{before:?} -> {after:?}"
    );
    // The Gate is told the call is declared, and open dispatches nothing of its own.
    assert_eq!(
        store.seen.take(),
        vec![("operation.open".to_owned(), OFFICE.to_owned(), true)]
    );
}

// Arm (v): the same open with no namespace named reads and writes as before the declaration.
#[tokio::test]
async fn an_unnamed_open_reads_and_writes_as_before() {
    let store = Store::new();
    store.define(TYPES).await;
    let before = store.rows().await;
    store.seen.take();
    let opened = store
        .call(&office_unnamed(), "operation.open", opening())
        .await;
    assert_eq!(opened["namespace"], "local", "{opened}");
    assert_eq!(opened["type"]["namespace"], TYPES, "{opened}");
    let after = store.rows().await;
    assert_eq!(
        changed(&before, &after),
        vec![
            ("operations".to_owned(), "local".to_owned()),
            ("records".to_owned(), "local".to_owned()),
        ],
        "{before:?} -> {after:?}"
    );
    let seen = store.seen.take();
    assert_eq!(seen.len(), 1, "{seen:?}");
    assert_eq!(seen[0].0, "operation.open");
    assert!(!seen[0].2, "{seen:?}");
}

// Arm (vi): a named record reads the operation it appends to in the named namespace, which is
// outside the caller's default read set, and writes there alone. Control: the same record with no
// namespace named does not find the operation.
#[tokio::test]
async fn a_named_record_reads_its_operation_outside_the_default_read_set() {
    let store = Store::new();
    store.define(TYPES).await;
    let opened = store.call(&office(), "operation.open", opening()).await;
    let operation = opened["operation_id"].as_str().expect("operation id");
    let items = json!([{"kind": "act", "key": "request-1", "step": "request"}]);

    let refused = store
        .refused(
            &office_unnamed(),
            "operation.record",
            json!({"operation": operation, "items": items}),
        )
        .await;
    assert!(refused.contains("not found"), "{refused}");

    let before = store.rows().await;
    store.seen.take();
    let recorded = store
        .call(
            &office(),
            "operation.record",
            json!({"operation": operation, "items": items}),
        )
        .await;
    assert_eq!(recorded["recorded"][0]["replayed"], false, "{recorded}");
    let after = store.rows().await;
    assert_eq!(
        changed(&before, &after),
        vec![("records".to_owned(), OFFICE.to_owned())],
        "{before:?} -> {after:?}"
    );
    // A record with no document item dispatches nothing of its own.
    assert_eq!(
        store.seen.take(),
        vec![("operation.record".to_owned(), OFFICE.to_owned(), true)]
    );
}

// Arm (x): a type published under one id in two namespaces of the read set is refused as
// ambiguous, naming both, with nothing written. Control: naming one as type_namespace opens it.
#[tokio::test]
async fn a_type_in_two_namespaces_of_the_read_set_is_ambiguous() {
    let store = Store::new();
    store.define(TYPES).await;
    store.define(OTHER_TYPES).await;
    let before = store.rows().await;
    let refused = store
        .refused(&reader_of_both(), "operation.open", opening())
        .await;
    assert!(refused.contains("ambiguous_type"), "{refused}");
    assert!(refused.contains(TYPES), "{refused}");
    assert!(refused.contains(OTHER_TYPES), "{refused}");
    assert_eq!(store.rows().await, before);

    let mut params = opening();
    params["type_namespace"] = json!(OTHER_TYPES);
    let opened = store
        .call(&reader_of_both(), "operation.open", params)
        .await;
    assert_eq!(opened["namespace"], OFFICE, "{opened}");
    assert_eq!(opened["type"]["namespace"], OTHER_TYPES, "{opened}");
}

/// The office's operation, opened and with one act recorded, exported as a records document from
/// a store of its own.
async fn office_document() -> Value {
    let store = Store::new();
    store.define(TYPES).await;
    let opened = store.call(&office(), "operation.open", opening()).await;
    let operation = opened["operation_id"].as_str().expect("operation id");
    store
        .call(
            &office(),
            "operation.record",
            json!({
                "operation": operation,
                "items": [{"kind": "act", "key": "request-1", "step": "request"}],
            }),
        )
        .await;
    store
        .call(&office(), "operation.export_records", json!({}))
        .await
}

/// A store that publishes the types and holds no operation.
async fn types_store() -> Store {
    let store = Store::new();
    store.define(TYPES).await;
    store.seen.take();
    store
}

// Arm (i) for import_records: a caller whose default read set does not hold the namespace that
// publishes the pinned type imports nothing, and no row is written.
#[tokio::test]
async fn a_named_import_reads_nothing_outside_the_default_read_set() {
    let document = office_document().await;
    let store = types_store().await;
    let before = store.rows().await;
    let refused = store
        .refused(
            &outsider(),
            "operation.import_records",
            json!({"document": document}),
        )
        .await;
    assert!(refused.contains("definition_missing"), "{refused}");
    assert_eq!(store.rows().await, before);
}

// Arms (iii) and (vii) for import_records: a second office imports the office's operation into its
// own namespace, finding the pinned type in its default read set. Rows land in that namespace
// alone, the Gate is told the call is declared, and the import dispatches nothing of its own.
// Exported again from there, the document is the one imported.
#[tokio::test]
async fn a_second_office_imports_into_its_own_namespace_alone() {
    let document = office_document().await;
    let store = types_store().await;
    let before = store.rows().await;
    let imported = store
        .call(
            &second_office(),
            "operation.import_records",
            json!({"document": document}),
        )
        .await;
    assert_eq!(
        imported["operations"].as_array().map(Vec::len),
        Some(1),
        "{imported}"
    );
    let after = store.rows().await;
    assert_eq!(
        changed(&before, &after),
        vec![
            ("operations".to_owned(), SECOND_OFFICE.to_owned()),
            ("records".to_owned(), SECOND_OFFICE.to_owned()),
        ],
        "{before:?} -> {after:?}"
    );
    assert_eq!(
        store.seen.take(),
        vec![(
            "operation.import_records".to_owned(),
            SECOND_OFFICE.to_owned(),
            true
        )]
    );
    let exported = store
        .call(&second_office(), "operation.export_records", json!({}))
        .await;
    assert_eq!(exported, document);
}

// Arm (v) for import_records: the same import with no namespace named writes local, as before the
// declaration, and the Gate is told the call is not declared.
#[tokio::test]
async fn an_unnamed_import_writes_local_as_before() {
    let document = office_document().await;
    let store = types_store().await;
    let before = store.rows().await;
    store
        .call(
            &office_unnamed(),
            "operation.import_records",
            json!({"document": document}),
        )
        .await;
    let after = store.rows().await;
    assert_eq!(
        changed(&before, &after),
        vec![
            ("operations".to_owned(), "local".to_owned()),
            ("records".to_owned(), "local".to_owned()),
        ],
        "{before:?} -> {after:?}"
    );
    let seen = store.seen.take();
    assert_eq!(seen.len(), 1, "{seen:?}");
    assert_eq!(seen[0].0, "operation.import_records");
    assert!(!seen[0].2, "{seen:?}");
}

// Arm (iv) needs a Gate-minted read-set API; the present Gate returns Allow/Deny only.
// These cases exercise the separate, executable denial arms (viii) and (ix).

async fn denied_write_fixture(verb: &str, document: &Value, caller: &Caller) -> (Store, Value) {
    let store = types_store().await;
    let params = match verb {
        "operation.open" => opening(),
        "operation.record" => {
            store
                .call(
                    caller,
                    "operation.import_records",
                    json!({"document":document}),
                )
                .await;
            json!({
                "operation": document["operations"][0]["operation_id"],
                "items": [{"kind":"act","key":"gate-controlled-act","step":"request"}]
            })
        }
        "operation.import_records" => json!({"document":document}),
        _ => panic!("unexpected declared verb {verb}"),
    };
    store.seen.take();
    (store, params)
}

fn set_policy(store: &Store, policy: Policy) {
    *store.seen.policy.lock().expect("policy") = policy;
    store.seen.take();
}

async fn assert_policy_refusal(store: &Store, verb: &str, params: &Value, reason: &str) {
    let before = store.rows().await;
    let error = store
        .dispatch_result(&office(), verb, params.clone())
        .await
        .expect_err("the gate must refuse before the handler runs");
    match error {
        RuntimeError::PermissionDenied {
            verb: denied,
            reason: actual,
            ..
        } => {
            assert_eq!(denied, verb);
            assert_eq!(actual, reason);
        }
        other => panic!("expected the exact policy refusal, got {other:?}"),
    }
    assert_eq!(
        store.rows().await,
        before,
        "a policy refusal writes no rows"
    );
    assert_eq!(
        store.seen.take(),
        vec![(verb.to_owned(), OFFICE.to_owned(), true)],
        "no nested handler read may run after a denied request"
    );
}

async fn assert_control_writes(store: &Store, caller: &Caller, verb: &str, params: Value) {
    let before = store.rows().await;
    let reply = store.call(caller, verb, params).await;
    match verb {
        "operation.open" => {
            assert_eq!(reply["namespace"], caller.named.unwrap_or("local"));
            assert_eq!(reply["type"]["namespace"], TYPES);
        }
        "operation.record" => assert_eq!(reply["recorded"][0]["replayed"], false),
        "operation.import_records" => {
            assert_eq!(reply["operations"].as_array().map(Vec::len), Some(1));
        }
        _ => unreachable!(),
    }
    let namespace = caller.named.unwrap_or("local");
    let expected = if verb == "operation.record" {
        vec![("records".to_owned(), namespace.to_owned())]
    } else {
        vec![
            ("operations".to_owned(), namespace.to_owned()),
            ("records".to_owned(), namespace.to_owned()),
        ]
    };
    assert_eq!(changed(&before, &store.rows().await), expected);
    assert_eq!(
        store.seen.take(),
        vec![(
            verb.to_owned(),
            namespace.to_owned(),
            caller.named.is_some()
        )]
    );
}

async fn declared_refusal_case(verb: &str) {
    let document = office_document().await;
    let (store, params) = denied_write_fixture(verb, &document, &office()).await;
    set_policy(&store, Policy::RefuseDeclared);
    assert_policy_refusal(&store, verb, &params, DECLARED_DENIAL).await;

    // The record control keeps the exact operation id and payload, importing its ordinary
    // history into local in a second store so the unnamed call may lawfully append there.
    let (control, same_params) = denied_write_fixture(verb, &document, &office_unnamed()).await;
    assert_eq!(same_params, params);
    set_policy(&control, Policy::RefuseDeclared);
    assert_control_writes(&control, &office_unnamed(), verb, same_params).await;
}

async fn namespace_refusal_case(verb: &str) {
    let document = office_document().await;
    let (store, params) = denied_write_fixture(verb, &document, &office()).await;
    set_policy(&store, Policy::OfficeOwner);
    // The denied caller already claims OFFICE in owned_namespaces; admission must still use
    // the actor-bound policy, not the claimed ownership or the explicit namespace alone.
    assert_policy_refusal(&store, verb, &params, OFFICE_DENIAL).await;
    let admitted = Caller {
        actor: OFFICE_OWNER,
        named: Some(OFFICE),
        visible: &[TYPES],
    };
    assert_control_writes(&store, &admitted, verb, params).await;
}

#[tokio::test]
async fn declared_gate_refuses_open_but_allows_the_same_unnamed_call() {
    declared_refusal_case("operation.open").await;
}

#[tokio::test]
async fn declared_gate_refuses_record_but_allows_the_same_unnamed_call() {
    declared_refusal_case("operation.record").await;
}

#[tokio::test]
async fn declared_gate_refuses_import_but_allows_the_same_unnamed_call() {
    declared_refusal_case("operation.import_records").await;
}

#[tokio::test]
async fn namespace_gate_refuses_open_but_allows_the_authorized_actor() {
    namespace_refusal_case("operation.open").await;
}

#[tokio::test]
async fn namespace_gate_refuses_record_but_allows_the_authorized_actor() {
    namespace_refusal_case("operation.record").await;
}

#[tokio::test]
async fn namespace_gate_refuses_import_but_allows_the_authorized_actor() {
    namespace_refusal_case("operation.import_records").await;
}

#[tokio::test]
async fn defining_in_an_existing_operations_namespace_preserves_earlier_operations() {
    let store = Store::new();
    let opened = store.call(&office(), "operation.open", json!({})).await;
    let operation = opened["operation_id"].as_str().expect("operation id");
    assert_eq!(opened["namespace"], OFFICE);
    let before = store.rows().await;

    // ADR-222 A19 admits this definition even though the namespace already has an operation.
    store.define(OFFICE).await;
    assert_eq!(
        changed(&before, &store.rows().await),
        vec![("definitions".to_owned(), OFFICE.to_owned())]
    );
    let after_define = store.rows().await;
    let refusal = store.refused(&office(), "operation.open", json!({})).await;
    assert!(refusal.contains("instance_in_type_namespace"), "{refusal}");
    assert_eq!(store.rows().await, after_define);

    let recorded = store
        .call(
            &office(),
            "operation.record",
            json!({
                "operation": operation,
                "items": [{"kind":"fact","key":"already-open","field":"note","value":"observed"}]
            }),
        )
        .await;
    assert_eq!(recorded["recorded"][0]["key"], "already-open");
    assert_eq!(
        changed(&after_define, &store.rows().await),
        vec![("records".to_owned(), OFFICE.to_owned())]
    );

    let exported = store
        .call(
            &author(OFFICE),
            "operation.export_records",
            json!({"ids": [operation]}),
        )
        .await;
    assert_eq!(exported["operations"][0]["operation_id"], operation);
    assert_eq!(
        exported["operations"][0]["records"][0]["caller_key"],
        "already-open"
    );
}
