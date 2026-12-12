//! `operation.open`, `operation.record`, `operation.import_records`, `operation.propose`,
//! `operation.approve`, `operation.contract`, `operation.conform` and `operation.replay` as declared verbs (ADR-007, declared verbs): called with a namespace named, each writes that
//! namespace alone and reads the caller's default read set beside it. Run against an in-memory store with the joint filing of the
//! acceptance cases.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use khive_pack_operation::OperationPack;
use khive_runtime::{
    AllowAllGate, Gate, GateDecision, GateError, GateRequest, KhiveRuntime, Namespace,
    PackRegistry, RequestIdentity, RequestScope, RuntimeConfig, RuntimeError, VerbRegistry,
    VerbRegistryBuilder, VerifiedActor,
};
use khive_storage::SqlStatement;
use khive_types::Pack;
use serde_json::{json, Value};

use khive_pack_forms as _;
use khive_pack_kg as _;

#[path = "declared_scope_7274/four.rs"]
mod scoped_four;

#[path = "declared_scope_7274/core.rs"]
mod scoped_core;

const TYPES: &str = "filing-types";
const OTHER_TYPES: &str = "filing-types-2";
const PREPARER: &str = "preparer-1";
const OFFICE: &str = "office-2";
const SECOND_OFFICE: &str = "office-3";

const OFFICE_OWNER: &str = "office-owner";
const DECLARED_DENIAL: &str = "declared requests are refused";
const HOST_SCOPE_DENIAL: &str = "this host read set is refused";
const OFFICE_DENIAL: &str = "actor may not write this office";
const TYPES_DENIAL: &str = "actor may not propose these types";
const GOAL: &str = "zoning permit";

#[derive(Debug, Default, Clone, Copy)]
enum Policy {
    #[default]
    Allow,
    RefuseDeclared,
    RefuseHostScope,
    OfficeOwner,
    TypesOwner,
}

/// Keeps the verb, the namespace and the declared flag of every request the gate is asked about.
/// One Gate request as the scoped tests read it: verb, write namespace, declared flag, read set.
type ScopedRequest = (String, String, bool, Vec<String>);

#[derive(Debug, Default)]
struct Seen {
    requests: Mutex<Vec<(String, String, bool)>>,
    scopes: Mutex<Vec<ScopedRequest>>,
    policy: Mutex<Policy>,
}

impl Seen {
    fn take(&self) -> Vec<(String, String, bool)> {
        std::mem::take(&mut *self.requests.lock().expect("seen"))
    }

    fn take_scopes(&self) -> Vec<ScopedRequest> {
        std::mem::take(&mut *self.scopes.lock().expect("seen scopes"))
    }
}

impl Gate for Seen {
    fn check(&self, request: &GateRequest) -> Result<GateDecision, GateError> {
        self.scopes.lock().expect("seen scopes").push((
            request.verb.to_string(),
            request.namespace.as_str().to_owned(),
            request.context.declared_default_read,
            request
                .read_set
                .iter()
                .map(|ns| ns.as_str().to_owned())
                .collect(),
        ));
        self.requests.lock().expect("seen").push((
            request.verb.to_string(),
            request.namespace.as_str().to_owned(),
            request.context.declared_default_read,
        ));
        match *self.policy.lock().expect("policy") {
            Policy::RefuseDeclared if request.context.declared_default_read => {
                Ok(GateDecision::deny(DECLARED_DENIAL))
            }
            Policy::RefuseHostScope
                if request
                    .read_set
                    .iter()
                    .map(Namespace::as_str)
                    .eq([OFFICE, SECOND_OFFICE])
                    || request
                        .read_set
                        .iter()
                        .map(Namespace::as_str)
                        .eq([TYPES, OTHER_TYPES]) =>
            {
                Ok(GateDecision::deny(HOST_SCOPE_DENIAL))
            }
            Policy::OfficeOwner
                if request.namespace.as_str() == OFFICE
                    && request.actor.binding_id() != Some(OFFICE_OWNER)
                    && matches!(
                        request.verb.as_str(),
                        "operation.open"
                            | "operation.record"
                            | "operation.import_records"
                            | "operation.approve"
                    ) =>
            {
                Ok(GateDecision::deny(OFFICE_DENIAL))
            }
            Policy::TypesOwner
                if request.namespace.as_str() == TYPES
                    && request.actor.binding_id() != Some(OFFICE_OWNER)
                    && matches!(
                        request.verb.as_str(),
                        "operation.propose" | "operation.replay"
                    ) =>
            {
                Ok(GateDecision::deny(TYPES_DENIAL))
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

/// Names the type namespace and reads the office by default.
fn proposer() -> Caller {
    Caller {
        actor: "type-author",
        named: Some(TYPES),
        visible: &[OFFICE],
    }
}

/// The same actor naming no namespace.
fn proposer_unnamed() -> Caller {
    Caller {
        actor: "type-author",
        named: None,
        visible: &[OFFICE],
    }
}

/// Names the type namespace and does not read the office.
fn proposer_outside() -> Caller {
    Caller {
        actor: "type-author",
        named: Some(TYPES),
        visible: &[],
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
        builder.with_visible_namespaces(vec![
            Namespace::parse(TYPES).unwrap(),
            Namespace::parse(OFFICE).unwrap(),
        ]);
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

    fn scoped_requests(&self) -> Vec<ScopedRequest> {
        self.seen.take_scopes()
    }

    async fn host_dispatch(
        &self,
        verb: &str,
        params: Value,
        write: &str,
        read: &[&str],
    ) -> Result<Value, String> {
        let scope = RequestScope::new(
            Namespace::parse(write).unwrap(),
            read.iter()
                .map(|name| Namespace::parse(name).unwrap())
                .collect(),
            vec![],
        )
        .unwrap();
        self.registry
            .dispatch_as_with_scope(verb, params, VerifiedActor::new(PREPARER).unwrap(), scope)
            .await
            .map_err(|error| error.to_string())
    }

    async fn unscoped_dispatch(&self, verb: &str, params: Value) -> Result<Value, String> {
        self.registry
            .dispatch_as(verb, params, VerifiedActor::new(PREPARER).unwrap())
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
            (
                "proposals",
                "SELECT namespace, COUNT(*) AS count FROM operation_proposals GROUP BY namespace",
            ),
            (
                "approvals",
                "SELECT namespace, COUNT(*) AS count FROM operation_approvals GROUP BY namespace",
            ),
            (
                "scoreboards",
                "SELECT namespace, COUNT(*) AS count FROM operation_scoreboards GROUP BY namespace",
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

// Arm (iv) host-named read-set coverage is in the scoped test modules above.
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
    store.seen.take_scopes();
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

/// The office's one operation of the goal, opened with no type: an applicant bound, a submission,
/// then the goal reached. Gives the key of its trace group.
async fn office_trace(store: &Store) -> String {
    // A form of the office, whose terms make applicant a role there.
    store
        .call(
            &office(),
            "forms.load",
            json!({"document": {
                "form_id": "PR-1",
                "revision": "2030-01",
                "title": "Permit",
                "source": {"url": "https://forms.example/PR-1.pdf", "sha256": "6".repeat(64)},
                "document_type": {"id": "permit", "name": "Permit", "origin": "applicant"},
                "subjects": [{"id": "applicant", "kind": "person", "role": "applicant"}],
                "terms": {"kinds": ["person"], "roles": ["applicant"]},
                "fields": [{"name": "parcel number", "definition": "The number of the parcel.",
                    "value_type": "text"}],
                "items": [{"label": "Field", "page": 1, "order": 1, "item_kind": "text",
                    "about": "applicant", "filled_by": "applicant", "field": "parcel number"}]
            }}),
        )
        .await;
    for document in [
        json!({"goal_list": {"version": 1, "goals": [{"term": GOAL}]}}),
        json!({"word_list": {"version": 1, "words": [{"word": "granted", "means": "reached"}]}}),
    ] {
        store
            .call(&office(), "operation.define", json!({"document": document}))
            .await;
    }
    let opened = store
        .call(&office(), "operation.open", json!({"goals": [GOAL]}))
        .await;
    let operation = opened["operation_id"].as_str().expect("operation id");
    store
        .call(
            &office(),
            "operation.record",
            json!({"operation": operation, "items": [
                {"kind": "binding", "key": "b1", "slot": "applicant",
                    "identity": {"kind": "person", "key": "a1"}, "role": "applicant",
                    "observed_at": "2030-01-01T00:00:00Z"},
                {"kind": "act", "key": "a1", "act_type": "submit", "by": "applicant",
                    "observed_at": "2030-01-02T00:00:00Z"},
                {"kind": "observation", "key": "o1", "word": "granted", "producer": "registry",
                    "observed_at": "2030-01-03T00:00:00Z"},
            ]}),
        )
        .await;
    let traces = store
        .call(&office(), "operation.traces", json!({"goal": GOAL}))
        .await;
    traces["groups"][0]["key"]
        .as_str()
        .unwrap_or_else(|| panic!("a group in {traces}"))
        .to_owned()
}

fn proposing(trace: &str) -> Value {
    json!({"goal": GOAL, "trace": trace, "type": "permit-filing",
        "approvers": {"slot:applicant": ["clerk"], "outcome": ["clerk"]}})
}

/// The ids of the kg proposals a call naming `caller`'s namespace lists.
async fn proposal_ids(store: &Store, caller: &Caller) -> Vec<String> {
    let listed = store
        .call(caller, "list", json!({"kind": "proposal", "actor": "*"}))
        .await;
    listed["items"]
        .as_array()
        .unwrap_or_else(|| panic!("items in {listed}"))
        .iter()
        .map(|item| item["id"].as_str().expect("id").to_owned())
        .collect()
}

// Propose reads operations and writes a proposal of a type. Arm (vi) has no subject here, as
// propose appends to no operation, and neither has arm (x), as propose names a type to propose
// in the namespace it writes and resolves none in the read set. Arm (iv) is covered by the scoped test modules above.

// Arm (i) for propose: a caller naming the type namespace whose default read set does not hold
// the office reads no trace of the office's operations, names nothing of it, and writes nothing.
#[tokio::test]
async fn a_named_propose_reads_no_operation_outside_the_default_read_set() {
    let store = Store::new();
    let trace = office_trace(&store).await;
    let before = store.rows().await;
    let refused = store
        .refused(&proposer_outside(), "operation.propose", proposing(&trace))
        .await;
    assert!(refused.contains("trace_unknown"), "{refused}");
    assert!(!refused.contains(OFFICE), "{refused}");
    assert_eq!(store.rows().await, before);
    assert_eq!(
        proposal_ids(&store, &author(TYPES)).await,
        Vec::<String>::new()
    );
}

// Arms (iii) and (vii) for propose: the proposal and its row land in the type namespace alone, the
// Gate is told the call is declared, and what propose dispatches stays in the type namespace.
#[tokio::test]
async fn a_named_propose_writes_the_type_namespace_alone() {
    let store = Store::new();
    let trace = office_trace(&store).await;
    let before = store.rows().await;
    store.seen.take();
    let proposed = store
        .call(&proposer(), "operation.propose", proposing(&trace))
        .await;
    assert_eq!(proposed["namespace"], TYPES, "{proposed}");
    assert_eq!(
        changed(&before, &store.rows().await),
        vec![("proposals".to_owned(), TYPES.to_owned())]
    );
    let seen = store.seen.take();
    assert_eq!(
        seen[0],
        ("operation.propose".to_owned(), TYPES.to_owned(), true),
        "{seen:?}"
    );
    assert!(
        seen.iter().all(|(_, namespace, _)| namespace == TYPES),
        "{seen:?}"
    );
    let id = proposed["proposal"].as_str().expect("proposal id");
    assert_eq!(
        proposal_ids(&store, &author(TYPES)).await,
        vec![id.to_owned()]
    );
    assert_eq!(proposal_ids(&store, &office()).await, Vec::<String>::new());
}

// Arm (v) for propose: with no namespace named it writes local, as an undeclared verb does, and
// the Gate is told the call is not declared.
#[tokio::test]
async fn an_unnamed_propose_writes_local_as_before() {
    let store = Store::new();
    let trace = office_trace(&store).await;
    let before = store.rows().await;
    store.seen.take();
    let proposed = store
        .call(&proposer_unnamed(), "operation.propose", proposing(&trace))
        .await;
    assert_eq!(proposed["namespace"], "local", "{proposed}");
    assert_eq!(
        changed(&before, &store.rows().await),
        vec![("proposals".to_owned(), "local".to_owned())]
    );
    let seen = store.seen.take();
    assert_eq!(seen[0].0, "operation.propose", "{seen:?}");
    assert!(!seen[0].2, "{seen:?}");
}

async fn assert_propose_refused(store: &Store, caller: &Caller, trace: &str, reason: &str) {
    let before = store.rows().await;
    let error = store
        .dispatch_result(caller, "operation.propose", proposing(trace))
        .await
        .expect_err("the gate must refuse before the handler runs");
    match error {
        RuntimeError::PermissionDenied {
            verb: denied,
            reason: actual,
            ..
        } => {
            assert_eq!(denied, "operation.propose");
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
        vec![("operation.propose".to_owned(), TYPES.to_owned(), true)],
        "no nested handler read may run after a denied request"
    );
    assert_eq!(
        proposal_ids(store, &author(TYPES)).await,
        Vec::<String>::new()
    );
    store.seen.take();
}

// Arm (viii) for propose: a Gate refusing declared requests refuses the named call, with nothing
// written. Control: the same call with no namespace named passes that Gate.
#[tokio::test]
async fn declared_gate_refuses_propose_but_allows_the_same_unnamed_call() {
    let store = Store::new();
    let trace = office_trace(&store).await;
    set_policy(&store, Policy::RefuseDeclared);
    assert_propose_refused(&store, &proposer(), &trace, DECLARED_DENIAL).await;
    let before = store.rows().await;
    let proposed = store
        .call(&proposer_unnamed(), "operation.propose", proposing(&trace))
        .await;
    assert_eq!(proposed["namespace"], "local", "{proposed}");
    assert_eq!(
        changed(&before, &store.rows().await),
        vec![("proposals".to_owned(), "local".to_owned())]
    );
}

// Arm (ix) for propose: a Gate refusing this actor's writes to the type namespace refuses the named
// call, with nothing written there. Control: the actor the Gate admits proposes there.
#[tokio::test]
async fn a_gate_refusing_the_type_namespace_refuses_propose_but_allows_the_authorized_actor() {
    let store = Store::new();
    let trace = office_trace(&store).await;
    set_policy(&store, Policy::TypesOwner);
    assert_propose_refused(&store, &proposer(), &trace, TYPES_DENIAL).await;
    let admitted = Caller {
        actor: OFFICE_OWNER,
        named: Some(TYPES),
        visible: &[OFFICE],
    };
    let before = store.rows().await;
    let proposed = store
        .call(&admitted, "operation.propose", proposing(&trace))
        .await;
    assert_eq!(proposed["namespace"], TYPES, "{proposed}");
    assert_eq!(
        changed(&before, &store.rows().await),
        vec![("proposals".to_owned(), TYPES.to_owned())]
    );
}

// Approve reads a published version in the default read set and writes one approval in the
// namespace the call writes, checked against that namespace's newest approver list. Arm (vi) has
// no subject here, as approve appends to no operation. Arm (iv) is covered by the scoped test modules above.

const SIGN_OFF: &str = "sign-off";

fn sign_off() -> Value {
    json!({"operation_types": [{"id": SIGN_OFF, "version": 1, "slots": [{"name": "clerk"}],
        "steps": [{"name": "sign", "by": "clerk", "outcome": true}],
        "approvers": {"slot:clerk": ["auditor"], "outcome": ["auditor"]}}]})
}

/// A store publishing the type in the type namespace, with an approver list giving the preparer
/// and the office owner the auditor role in the office and in local.
async fn sign_off_store() -> Store {
    let store = Store::new();
    store
        .call(
            &author(TYPES),
            "operation.define",
            json!({"document": sign_off()}),
        )
        .await;
    let list = json!({"document": {"approver_list": {"version": 1, "approvers": [
        {"actor": PREPARER, "roles": ["auditor"]},
        {"actor": OFFICE_OWNER, "roles": ["auditor"]}]}}});
    let local = Caller {
        actor: "type-author",
        named: None,
        visible: &[],
    };
    for lister in [author(OFFICE), local] {
        store.call(&lister, "operation.define", list.clone()).await;
    }
    store.seen.take();
    store
}

fn outcome(contract: &Value) -> &Value {
    contract["parts"]
        .as_array()
        .and_then(|parts| parts.iter().find(|part| part["part"] == "outcome"))
        .unwrap_or_else(|| panic!("outcome in {contract}"))
}

async fn sign_off_contract(store: &Store, caller: &Caller) -> Value {
    store
        .call(
            caller,
            "operation.contract",
            json!({"type": SIGN_OFF, "version": 1}),
        )
        .await
}

/// An approval of the outcome part at its digest, read with no namespace named.
async fn approving(store: &Store) -> Value {
    let contract = sign_off_contract(store, &office_unnamed()).await;
    store.seen.take();
    json!({"type": SIGN_OFF, "version": 1, "part": "outcome",
        "part_digest": outcome(&contract)["digest"], "role": "auditor"})
}

// Arm (i) for approve: a caller whose default read set does not hold the type namespace finds no
// published version, is told to approve through a proposal, names nothing of that namespace, and
// writes nothing.
#[tokio::test]
async fn a_named_approve_reads_no_version_outside_the_default_read_set() {
    let store = sign_off_store().await;
    let params = approving(&store).await;
    let before = store.rows().await;
    let refused = store
        .refused(&outsider(), "operation.approve", params)
        .await;
    assert!(refused.contains("proposal_required"), "{refused}");
    assert!(!refused.contains(TYPES), "{refused}");
    assert_eq!(store.rows().await, before);
}

// Arms (iii) and (vii) for approve: the approval lands in the named namespace alone, the Gate is
// told the call is declared, and approve dispatches nothing of its own. The approval does not count
// in local.
#[tokio::test]
async fn a_named_approve_writes_the_named_namespace_alone() {
    let store = sign_off_store().await;
    let params = approving(&store).await;
    let before = store.rows().await;
    let approved = store.call(&office(), "operation.approve", params).await;
    assert_eq!(approved["written"], true, "{approved}");
    assert_eq!(approved["type_namespace"], TYPES, "{approved}");
    assert_eq!(
        changed(&before, &store.rows().await),
        vec![("approvals".to_owned(), OFFICE.to_owned())]
    );
    assert_eq!(
        store.seen.take(),
        vec![("operation.approve".to_owned(), OFFICE.to_owned(), true)]
    );
    let local_view = sign_off_contract(&store, &office_unnamed()).await;
    assert_eq!(outcome(&local_view)["approvals"], json!([]), "{local_view}");
}

// Arm (v) for approve: with no namespace named it writes local, checked against local's approver
// list, and the Gate is told the call is not declared.
#[tokio::test]
async fn an_unnamed_approve_writes_local_as_before() {
    let store = sign_off_store().await;
    let params = approving(&store).await;
    let before = store.rows().await;
    let approved = store
        .call(&office_unnamed(), "operation.approve", params)
        .await;
    assert_eq!(approved["written"], true, "{approved}");
    assert_eq!(
        changed(&before, &store.rows().await),
        vec![("approvals".to_owned(), "local".to_owned())]
    );
    let seen = store.seen.take();
    assert_eq!(seen.len(), 1, "{seen:?}");
    assert_eq!(seen[0].0, "operation.approve");
    assert!(!seen[0].2, "{seen:?}");
}

// Arm (viii) for approve: a Gate refusing declared requests refuses the named call, with nothing
// written. Control: the same call with no namespace named passes that Gate.
#[tokio::test]
async fn declared_gate_refuses_approve_but_allows_the_same_unnamed_call() {
    let store = sign_off_store().await;
    let params = approving(&store).await;
    set_policy(&store, Policy::RefuseDeclared);
    assert_policy_refusal(&store, "operation.approve", &params, DECLARED_DENIAL).await;
    let before = store.rows().await;
    let approved = store
        .call(&office_unnamed(), "operation.approve", params)
        .await;
    assert_eq!(approved["written"], true, "{approved}");
    assert_eq!(
        changed(&before, &store.rows().await),
        vec![("approvals".to_owned(), "local".to_owned())]
    );
}

// Arm (ix) for approve: a Gate refusing this actor's writes to the office refuses the named call,
// with nothing written, although the office's approver list gives the actor the role. Control: the
// actor the Gate admits approves there.
#[tokio::test]
async fn a_gate_refusing_the_office_refuses_approve_but_allows_the_authorized_actor() {
    let store = sign_off_store().await;
    let params = approving(&store).await;
    set_policy(&store, Policy::OfficeOwner);
    assert_policy_refusal(&store, "operation.approve", &params, OFFICE_DENIAL).await;
    let admitted = Caller {
        actor: OFFICE_OWNER,
        named: Some(OFFICE),
        visible: &[TYPES],
    };
    let before = store.rows().await;
    let approved = store.call(&admitted, "operation.approve", params).await;
    assert_eq!(approved["written"], true, "{approved}");
    assert_eq!(
        changed(&before, &store.rows().await),
        vec![("approvals".to_owned(), OFFICE.to_owned())]
    );
}

// Arm (x) for approve: a version published under one id in two namespaces of the read set is
// refused as ambiguous, naming both, with nothing written. Control: naming one as type_namespace
// approves it.
#[tokio::test]
async fn an_approve_of_a_type_in_two_namespaces_of_the_read_set_is_ambiguous() {
    let store = sign_off_store().await;
    store
        .call(
            &author(OTHER_TYPES),
            "operation.define",
            json!({"document": sign_off()}),
        )
        .await;
    let params = approving(&store).await;
    let before = store.rows().await;
    let refused = store
        .refused(&reader_of_both(), "operation.approve", params.clone())
        .await;
    assert!(refused.contains("ambiguous_type"), "{refused}");
    assert!(refused.contains(TYPES), "{refused}");
    assert!(refused.contains(OTHER_TYPES), "{refused}");
    assert_eq!(store.rows().await, before);

    let mut named = params;
    named["type_namespace"] = json!(OTHER_TYPES);
    let approved = store
        .call(&reader_of_both(), "operation.approve", named)
        .await;
    assert_eq!(approved["type_namespace"], OTHER_TYPES, "{approved}");
    assert_eq!(
        changed(&before, &store.rows().await),
        vec![("approvals".to_owned(), OFFICE.to_owned())]
    );
}

// Contract reads a type in the default read set and lists the approvals of the namespace named
// (A25.5). It writes nothing, so arm (iii) counts no row; arms (vi) and (ix) have no subject, as it
// appends to no operation and writes nothing, and (vii) has none, as what it dispatches names its
// namespace. Arm (iv) is covered by the scoped test modules above.

// A25.5 with arms (iii) and (v) for contract: a caller naming the office reads a type of the types
// namespace and sees the office's approvals of it, writing nothing, and the Gate is told the call
// is declared. Control: with no namespace named it lists the approvals of local, which has none.
#[tokio::test]
async fn a_named_contract_lists_the_named_namespace_approvals_of_a_type_it_reads() {
    let store = sign_off_store().await;
    let params = approving(&store).await;
    store.call(&office(), "operation.approve", params).await;
    store.seen.take();
    let before = store.rows().await;

    let office_view = sign_off_contract(&store, &office()).await;
    assert_eq!(office_view["namespace"], TYPES, "{office_view}");
    assert_eq!(office_view["approvals_namespace"], OFFICE, "{office_view}");
    assert_eq!(
        outcome(&office_view)["approvals"][0]["actor"],
        PREPARER,
        "{office_view}"
    );
    assert_eq!(store.rows().await, before);
    assert_eq!(
        store.seen.take(),
        vec![("operation.contract".to_owned(), OFFICE.to_owned(), true)]
    );

    let local_view = sign_off_contract(&store, &office_unnamed()).await;
    assert_eq!(local_view["approvals_namespace"], "local", "{local_view}");
    assert_eq!(outcome(&local_view)["approvals"], json!([]), "{local_view}");
    let seen = store.seen.take();
    assert_eq!(seen.len(), 1, "{seen:?}");
    assert!(!seen[0].2, "{seen:?}");
}

// A25.5 with arm (i) for contract: a caller naming the office whose default read set does not hold
// the types namespace is refused as not found, as before, naming nothing of it.
#[tokio::test]
async fn a_named_contract_reads_no_type_outside_the_default_read_set() {
    let store = sign_off_store().await;
    let before = store.rows().await;
    let refused = store
        .refused(
            &outsider(),
            "operation.contract",
            json!({"type": SIGN_OFF, "version": 1}),
        )
        .await;
    assert!(refused.contains("type_not_found"), "{refused}");
    assert!(!refused.contains(TYPES), "{refused}");
    assert_eq!(store.rows().await, before);
}

// Arm (viii) for contract: a Gate refusing declared requests refuses the named call. Control: the
// same call with no namespace named passes that Gate.
#[tokio::test]
async fn declared_gate_refuses_contract_but_allows_the_same_unnamed_call() {
    let store = sign_off_store().await;
    set_policy(&store, Policy::RefuseDeclared);
    assert_policy_refusal(
        &store,
        "operation.contract",
        &json!({"type": SIGN_OFF, "version": 1}),
        DECLARED_DENIAL,
    )
    .await;
    let view = sign_off_contract(&store, &office_unnamed()).await;
    assert_eq!(view["namespace"], TYPES, "{view}");
}

// Arm (x) for contract: a type published under one id in two namespaces of the read set is refused
// as ambiguous, naming both. Control: naming one as type_namespace reads it.
#[tokio::test]
async fn a_contract_of_a_type_in_two_namespaces_of_the_read_set_is_ambiguous() {
    let store = sign_off_store().await;
    store
        .call(
            &author(OTHER_TYPES),
            "operation.define",
            json!({"document": sign_off()}),
        )
        .await;
    let refused = store
        .refused(
            &reader_of_both(),
            "operation.contract",
            json!({"type": SIGN_OFF, "version": 1}),
        )
        .await;
    assert!(refused.contains("ambiguous_type"), "{refused}");
    assert!(refused.contains(TYPES), "{refused}");
    assert!(refused.contains(OTHER_TYPES), "{refused}");
    let view = store
        .call(
            &reader_of_both(),
            "operation.contract",
            json!({"type": SIGN_OFF, "version": 1, "type_namespace": OTHER_TYPES}),
        )
        .await;
    assert_eq!(view["namespace"], OTHER_TYPES, "{view}");
    assert_eq!(view["approvals_namespace"], OFFICE, "{view}");
}

// Conform reads one operation against a version of a type: the version the operation pins, one
// looked up by type and version, or a proposal's (A15.8, A26.1). It writes nothing, so arm (iii)
// counts no row; arms (vi) and (ix) have no subject, as it appends to no operation and writes
// nothing, and (vii) has none, as it dispatches no verb. Arm (iv) is covered by the scoped test modules above.

/// The office's operation of the sign-off type, opened naming the office. The office has approved
/// no version, so the open names version 1 and `unapproved`.
async fn sign_off_operation(store: &Store) -> String {
    let opened = store
        .call(
            &office(),
            "operation.open",
            json!({"type": SIGN_OFF, "version": 1, "unapproved": true,
                "bindings": {"clerk": {"kind": "person", "key": PREPARER}}}),
        )
        .await;
    let operation = opened["operation_id"]
        .as_str()
        .unwrap_or_else(|| panic!("operation id in {opened}"))
        .to_owned();
    store.seen.take();
    operation
}

/// Names no namespace and reads the office and the types by default.
fn office_reader() -> Caller {
    Caller {
        actor: PREPARER,
        named: None,
        visible: &[OFFICE, TYPES],
    }
}

// A26.1 with arms (iii) and (v) for conform: a caller naming the office reads its operation against
// the version it pins, and against that version named, a type of the types namespace, writing
// nothing, and the Gate is told the call is declared. Control: with no namespace named the same
// caller's default read set does not hold the office, so the operation is not found, as before.
#[tokio::test]
async fn a_named_conform_reads_the_office_operation_against_a_type_it_reads() {
    let store = sign_off_store().await;
    let operation = sign_off_operation(&store).await;
    let before = store.rows().await;
    for params in [
        json!({"operation": operation}),
        json!({"operation": operation, "type": SIGN_OFF, "version": 1}),
    ] {
        let read = store.call(&office(), "operation.conform", params).await;
        assert_eq!(read["type"]["namespace"], TYPES, "{read}");
        assert_eq!(read["pinned"], true, "{read}");
        assert_eq!(
            store.seen.take(),
            vec![("operation.conform".to_owned(), OFFICE.to_owned(), true)]
        );
    }
    assert_eq!(store.rows().await, before);

    let refused = store
        .refused(
            &office_unnamed(),
            "operation.conform",
            json!({"operation": operation}),
        )
        .await;
    assert!(refused.contains("not found"), "{refused}");
    let seen = store.seen.take();
    assert_eq!(seen.len(), 1, "{seen:?}");
    assert!(!seen[0].2, "{seen:?}");
}

// A26.1 with arm (i) for conform: a caller naming the office whose default read set does not hold
// the types namespace is refused a version and a proposal kept there as `definition_missing`,
// because the operation's pinned definition is kept there too. Neither refusal shows anything of
// that namespace or of the type. Nothing is written. Control: the office,
// which reads the types namespace, reads the operation against the proposal.
#[tokio::test]
async fn a_named_conform_reads_no_type_outside_the_default_read_set() {
    let store = sign_off_store().await;
    let operation = sign_off_operation(&store).await;
    let trace = office_trace(&store).await;
    let proposed = store
        .call(&proposer(), "operation.propose", proposing(&trace))
        .await;
    let proposal = proposed["proposal"]
        .as_str()
        .unwrap_or_else(|| panic!("proposal id in {proposed}"))
        .to_owned();
    let before = store.rows().await;

    let refused = store
        .refused(
            &outsider(),
            "operation.conform",
            json!({"operation": operation, "type": SIGN_OFF, "version": 1}),
        )
        .await;
    assert!(refused.contains("definition_missing"), "{refused}");
    for hidden in [TYPES, "clerk", "outcome"] {
        assert!(!refused.contains(hidden), "{refused}");
    }
    let refused = store
        .refused(
            &outsider(),
            "operation.conform",
            json!({"operation": operation, "proposal": proposal}),
        )
        .await;
    assert!(refused.contains("definition_missing"), "{refused}");
    for hidden in [TYPES, "permit-filing", "applicant"] {
        assert!(!refused.contains(hidden), "{refused}");
    }
    assert_eq!(store.rows().await, before);

    let read = store
        .call(
            &office(),
            "operation.conform",
            json!({"operation": operation, "proposal": proposal}),
        )
        .await;
    assert_eq!(read["type"]["id"], "permit-filing", "{read}");
    assert_eq!(read["type"]["published_from_proposal"], false, "{read}");
    assert_eq!(store.rows().await, before);
}

// Arm (viii) for conform: a Gate refusing declared requests refuses the named call. Control: the
// same read with no namespace named, by a caller whose default read set holds the office and the
// types, passes that Gate.
#[tokio::test]
async fn declared_gate_refuses_conform_but_allows_the_same_unnamed_call() {
    let store = sign_off_store().await;
    let operation = sign_off_operation(&store).await;
    set_policy(&store, Policy::RefuseDeclared);
    assert_policy_refusal(
        &store,
        "operation.conform",
        &json!({"operation": operation}),
        DECLARED_DENIAL,
    )
    .await;
    let read = store
        .call(
            &office_reader(),
            "operation.conform",
            json!({"operation": operation}),
        )
        .await;
    assert_eq!(read["pinned"], true, "{read}");
}

// Arm (x) for conform: a type published under one id in two namespaces of the read set is refused
// as ambiguous, naming both. Control: naming one as type_namespace reads the operation against it.
#[tokio::test]
async fn a_conform_against_a_type_in_two_namespaces_of_the_read_set_is_ambiguous() {
    let store = sign_off_store().await;
    let operation = sign_off_operation(&store).await;
    store
        .call(
            &author(OTHER_TYPES),
            "operation.define",
            json!({"document": sign_off()}),
        )
        .await;
    let refused = store
        .refused(
            &reader_of_both(),
            "operation.conform",
            json!({"operation": operation, "type": SIGN_OFF, "version": 1}),
        )
        .await;
    assert!(refused.contains("ambiguous_type"), "{refused}");
    assert!(refused.contains(TYPES), "{refused}");
    assert!(refused.contains(OTHER_TYPES), "{refused}");
    let read = store
        .call(
            &reader_of_both(),
            "operation.conform",
            json!({"operation": operation, "type": SIGN_OFF, "version": 1,
                "type_namespace": OTHER_TYPES}),
        )
        .await;
    assert_eq!(read["type"]["namespace"], OTHER_TYPES, "{read}");
    assert_eq!(read["pinned"], false, "{read}");
}

// Replay reads operations of the default read set against a version of a type published in the
// namespace it writes, and writes one scoreboard row there (ADR-222 A38.4). Arm (vi) has no subject
// here, as replay appends to no operation, and neither has arm (x), as replay looks the type up in
// the namespace it writes alone. Arm (iv) is covered by the scoped test modules above.

const WAITING: &str = "waiting";

fn waiting() -> Value {
    json!({"operation_types": [{"id": WAITING, "version": 1, "slots": [{"name": "clerk"}],
        "status_words": ["clerk", "none"],
        "checks": [{"name": "waiting_on", "results": ["clerk", "none"]}],
        "steps": [{"name": "sign", "by": "clerk", "outcome": true}]}]})
}

/// A store publishing the type in the type namespace and in local, with one operation of it opened
/// naming the office and one result of its check recorded there. Gives the operation's id.
async fn replay_store() -> (Store, String) {
    let store = Store::new();
    let local = Caller {
        actor: "type-author",
        named: None,
        visible: &[],
    };
    for definer in [author(TYPES), local] {
        store
            .call(&definer, "operation.define", json!({"document": waiting()}))
            .await;
    }
    let opened = store
        .call(
            &office(),
            "operation.open",
            json!({"type": WAITING, "type_namespace": TYPES, "observed_at": "2030-01-01T00:00:00Z",
                "bindings": {"clerk": {"kind": "person", "key": PREPARER}}}),
        )
        .await;
    let operation = opened["operation_id"]
        .as_str()
        .unwrap_or_else(|| panic!("operation id in {opened}"))
        .to_owned();
    store
        .call(
            &office(),
            "operation.record",
            json!({"operation": operation, "items": [{"kind": "observation", "key": "m1",
                "word": "clerk", "producer": "desk", "check": "waiting_on",
                "observed_at": "2030-01-02T00:00:00Z"}]}),
        )
        .await;
    store.seen.take();
    (store, operation)
}

fn replaying(operation: &str) -> Value {
    json!({"type": WAITING, "version": 1, "operations": [operation], "label": "waiting_on"})
}

// Arm (i) for replay: a caller naming the type namespace whose default read set does not hold the
// office finds no operation of the office, names nothing of it, and writes nothing.
#[tokio::test]
async fn a_named_replay_reads_no_operation_outside_the_default_read_set() {
    let (store, operation) = replay_store().await;
    let before = store.rows().await;
    let refused = store
        .refused(
            &proposer_outside(),
            "operation.replay",
            replaying(&operation),
        )
        .await;
    assert!(refused.contains("not found"), "{refused}");
    assert!(!refused.contains(OFFICE), "{refused}");
    assert_eq!(store.rows().await, before);
}

// Arms (iii) and (vii) for replay: the scoreboard row lands in the type namespace alone, the Gate is
// told the call is declared, and what replay dispatches stays in the type namespace.
#[tokio::test]
async fn a_named_replay_writes_the_type_namespace_alone() {
    let (store, operation) = replay_store().await;
    let before = store.rows().await;
    let replayed = store
        .call(&proposer(), "operation.replay", replaying(&operation))
        .await;
    let row = &replayed["scoreboard"];
    assert_eq!(row["namespace"], TYPES, "{replayed}");
    assert_eq!(row["counts"]["measured"], 1, "{replayed}");
    assert_eq!(row["counts"]["label"]["moments"], 1, "{replayed}");
    assert_eq!(
        changed(&before, &store.rows().await),
        vec![("scoreboards".to_owned(), TYPES.to_owned())]
    );
    let seen = store.seen.take();
    assert_eq!(
        seen[0],
        ("operation.replay".to_owned(), TYPES.to_owned(), true),
        "{seen:?}"
    );
    assert!(
        seen.iter().all(|(_, namespace, _)| namespace == TYPES),
        "{seen:?}"
    );
}

// Arm (v) for replay: with no namespace named, by a caller whose default read set holds the office
// and the types, it reads the type of local and writes local, as an undeclared verb does, and the
// Gate is told the call is not declared.
#[tokio::test]
async fn an_unnamed_replay_writes_local_as_before() {
    let (store, operation) = replay_store().await;
    let before = store.rows().await;
    let replayed = store
        .call(&office_reader(), "operation.replay", replaying(&operation))
        .await;
    assert_eq!(replayed["scoreboard"]["namespace"], "local", "{replayed}");
    assert_eq!(
        changed(&before, &store.rows().await),
        vec![("scoreboards".to_owned(), "local".to_owned())]
    );
    let seen = store.seen.take();
    assert_eq!(seen[0].0, "operation.replay", "{seen:?}");
    assert!(!seen[0].2, "{seen:?}");
}

async fn assert_replay_refused(store: &Store, caller: &Caller, operation: &str, reason: &str) {
    let before = store.rows().await;
    let error = store
        .dispatch_result(caller, "operation.replay", replaying(operation))
        .await
        .expect_err("the gate must refuse before the handler runs");
    match error {
        RuntimeError::PermissionDenied {
            verb: denied,
            reason: actual,
            ..
        } => {
            assert_eq!(denied, "operation.replay");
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
        vec![("operation.replay".to_owned(), TYPES.to_owned(), true)],
        "no nested handler read may run after a denied request"
    );
}

// Arm (viii) for replay: a Gate refusing declared requests refuses the named call, with nothing
// written. Control: the same call with no namespace named passes that Gate.
#[tokio::test]
async fn declared_gate_refuses_replay_but_allows_the_same_unnamed_call() {
    let (store, operation) = replay_store().await;
    set_policy(&store, Policy::RefuseDeclared);
    assert_replay_refused(&store, &proposer(), &operation, DECLARED_DENIAL).await;
    let before = store.rows().await;
    let replayed = store
        .call(&office_reader(), "operation.replay", replaying(&operation))
        .await;
    assert_eq!(replayed["scoreboard"]["namespace"], "local", "{replayed}");
    assert_eq!(
        changed(&before, &store.rows().await),
        vec![("scoreboards".to_owned(), "local".to_owned())]
    );
}

// Arm (ix) for replay: a Gate refusing this actor's writes to the type namespace refuses the named
// call, with nothing written there. Control: the actor the Gate admits replays there.
#[tokio::test]
async fn a_gate_refusing_the_type_namespace_refuses_replay_but_allows_the_authorized_actor() {
    let (store, operation) = replay_store().await;
    set_policy(&store, Policy::TypesOwner);
    assert_replay_refused(&store, &proposer(), &operation, TYPES_DENIAL).await;
    let admitted = Caller {
        actor: OFFICE_OWNER,
        named: Some(TYPES),
        visible: &[OFFICE],
    };
    let before = store.rows().await;
    let replayed = store
        .call(&admitted, "operation.replay", replaying(&operation))
        .await;
    assert_eq!(replayed["scoreboard"]["namespace"], TYPES, "{replayed}");
    assert_eq!(
        changed(&before, &store.rows().await),
        vec![("scoreboards".to_owned(), TYPES.to_owned())]
    );
}
