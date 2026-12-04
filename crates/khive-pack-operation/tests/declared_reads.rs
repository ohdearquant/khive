//! `operation.open`, `operation.record` and `operation.import_records` as declared verbs (ADR-007,
//! declared verbs): called with a namespace named, each writes that namespace alone and reads the
//! caller's default read set beside it. Run against an in-memory store with the joint filing of the
//! acceptance cases.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use khive_pack_operation::OperationPack;
use khive_runtime::{
    AllowAllGate, Gate, GateDecision, GateError, GateRequest, KhiveRuntime, PackRegistry,
    RequestIdentity, RuntimeConfig, VerbRegistry, VerbRegistryBuilder,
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

/// Keeps the verb, the namespace and the declared flag of every request the gate is asked about.
#[derive(Debug, Default)]
struct Seen {
    requests: Mutex<Vec<(String, String, bool)>>,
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
        AllowAllGate.check(request)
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

    async fn dispatch(
        &self,
        caller: &Caller,
        verb: &str,
        mut params: Value,
    ) -> Result<Value, String> {
        if let (Some(namespace), Value::Object(map)) = (caller.named, &mut params) {
            map.insert("namespace".to_owned(), json!(namespace));
        }
        self.registry
            .dispatch_with_identity(verb, params, Some(caller.identity()))
            .await
            .map_err(|e| e.to_string())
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
