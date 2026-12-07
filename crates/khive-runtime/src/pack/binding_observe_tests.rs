//! Observe-mode namespace bindings on dispatch audit rows (ADR-007 point 6).

use super::*;
use async_trait::async_trait;
use khive_gate::{
    CallerEnrollmentGate, Gate, NamespaceBinding, NamespaceBindingMode, NamespaceBindings,
};
use khive_storage::{EventFilter, PageRequest};
use khive_types::{HandlerDef, Pack, VerbCategory, Visibility};
use serde_json::json;

use crate::pack::{
    AuditSuccessRowsMode, PackRuntime, RequestIdentity, VerbRegistry, VerbRegistryBuilder,
};
use crate::runtime::NamespaceToken;
use crate::{KhiveRuntime, RuntimeConfig};

const N: &str = "private-a";
const RECORD: &str = "0d3c9a52-1f4e-4b7a-9a21-6c2f0e8b4d17";

const fn handler(name: &'static str) -> HandlerDef {
    HandlerDef {
        name,
        description: "binding observe fixture",
        visibility: Visibility::Subhandler,
        category: VerbCategory::Declaration,
        params: &[],
    }
}

const KG: &[HandlerDef] = &[
    handler("list"),
    handler("create"),
    handler("get"),
    handler("update"),
    handler("whoami"),
];

struct FixturePack;

impl Pack for FixturePack {
    const NAME: &'static str = "binding_observe_fixture";
    const NOTE_KINDS: &'static [&'static str] = &[];
    const ENTITY_KINDS: &'static [&'static str] = &[];
    const HANDLERS: &'static [HandlerDef] = &[];
}

#[async_trait]
impl PackRuntime for FixturePack {
    fn name(&self) -> &str {
        "kg"
    }
    fn note_kinds(&self) -> &'static [&'static str] {
        &[]
    }
    fn entity_kinds(&self) -> &'static [&'static str] {
        &[]
    }
    fn handlers(&self) -> &'static [HandlerDef] {
        KG
    }

    async fn dispatch(
        &self,
        verb: &str,
        _params: Value,
        _registry: &VerbRegistry,
        _token: &NamespaceToken,
    ) -> Result<Value, RuntimeError> {
        Ok(response(verb))
    }
}

/// `get` and `update` return the record of `N` they name; the rest return nothing of `N`.
fn response(verb: &str) -> Value {
    match verb {
        "get" | "update" => json!({"id": RECORD, "namespace": N, "content": "x"}),
        _ => json!({"items": []}),
    }
}

const ACTORS: [&str; 4] = ["stranger", "reader", "writer", "owner"];

fn observed_gate() -> CallerEnrollmentGate {
    let bindings = NamespaceBindings::new(
        Some(NamespaceBindingMode::Observe),
        vec![NamespaceBinding {
            namespace: N.into(),
            read: vec!["reader".into(), "owner".into()],
            write: vec!["writer".into(), "owner".into()],
        }],
    )
    .unwrap();
    CallerEnrollmentGate::new(ACTORS.map(String::from).to_vec(), false)
        .with_namespace_bindings(bindings)
}

struct Rig {
    _runtime: KhiveRuntime,
    store: Arc<dyn EventStore>,
    registry: VerbRegistry,
}

fn make_rig(mode: AuditSuccessRowsMode, gate: CallerEnrollmentGate) -> Rig {
    let runtime = KhiveRuntime::new(RuntimeConfig {
        db_path: None,
        events_split: None,
        packs: vec!["kg".into()],
        ..RuntimeConfig::no_embeddings()
    })
    .unwrap();
    let token = runtime
        .authorize(Namespace::parse("local").unwrap())
        .unwrap();
    let store = runtime.events(&token).unwrap();
    let mut builder = VerbRegistryBuilder::new();
    builder.with_event_store(store.clone());
    builder.with_audit_success_rows_mode(mode);
    builder.register_trusted(FixturePack);
    let mut registry = builder.build().unwrap();
    registry.gate = Arc::new(gate);
    Rig {
        _runtime: runtime,
        store,
        registry,
    }
}

impl Rig {
    async fn call(&self, actor: &str, verb: &str, args: Value, intercepted: bool) -> Value {
        let identity = RequestIdentity {
            namespace: "local".into(),
            actor_id: Some(actor.into()),
            request_id: Some(7),
            ..RequestIdentity::default()
        };
        let result = if intercepted {
            self.registry
                .dispatch_intercepted_with_metadata_and_disposition(
                    verb,
                    &args,
                    Some(&identity),
                    |_| async {
                        Ok(crate::pack::InterceptedDispatchResult::new(
                            response(verb),
                            (),
                        ))
                    },
                )
                .await
                .map(|outcome| outcome.result)
        } else {
            self.registry
                .dispatch_with_disposition(verb, args, Some(identity))
                .await
        };
        result
            .unwrap_or_else(|error| panic!("{actor} {verb} is admitted in observe mode: {error:?}"))
    }

    async fn audit_rows(&self, verb: &str) -> Vec<Event> {
        let page = self
            .store
            .query_events(
                EventFilter::default(),
                PageRequest {
                    offset: 0,
                    limit: 128,
                },
            )
            .await
            .expect("event readback");
        assert!(
            page.items.len() < 128,
            "the whole bounded population is read"
        );
        page.items
            .into_iter()
            .filter(|row| row.kind == EventKind::Audit && row.verb == verb)
            .collect()
    }

    async fn one_row(&self, verb: &str) -> Event {
        let rows = self.audit_rows(verb).await;
        assert_eq!(rows.len(), 1, "one audit row for {verb}");
        rows.into_iter().next().unwrap()
    }
}

fn entries(row: &Event, key: &str) -> Vec<Value> {
    row.payload
        .get(key)
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
}

fn assert_entry(entry: &Value, actor: &str, access: &str) {
    assert_eq!(entry["namespace"], N, "{entry}");
    assert_eq!(entry["access"], access, "{entry}");
    assert!(
        entry["actor"]
            .as_str()
            .is_some_and(|label| label.ends_with(actor)),
        "{entry}"
    );
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn a_named_read_outside_the_read_list_is_admitted_and_recorded() {
    for intercepted in [false, true] {
        let rig = make_rig(AuditSuccessRowsMode::All, observed_gate());
        rig.call("stranger", "list", json!({"namespace": N}), intercepted)
            .await;
        let row = rig.one_row("list").await;
        let would_refuse = entries(&row, "would_refuse");
        assert_eq!(would_refuse.len(), 1, "{:?}", row.payload);
        assert_entry(&would_refuse[0], "stranger", "read");

        // Control: an actor in the read list writes no entry.
        let rig = make_rig(AuditSuccessRowsMode::All, observed_gate());
        rig.call("reader", "list", json!({"namespace": N}), intercepted)
            .await;
        let row = rig.one_row("list").await;
        assert!(
            row.payload.get("would_refuse").is_none(),
            "{:?}",
            row.payload
        );
    }
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn a_named_write_outside_the_write_list_is_admitted_and_recorded() {
    for intercepted in [false, true] {
        let rig = make_rig(AuditSuccessRowsMode::All, observed_gate());
        rig.call("reader", "create", json!({"namespace": N}), intercepted)
            .await;
        let would_refuse = entries(&rig.one_row("create").await, "would_refuse");
        assert_eq!(would_refuse.len(), 1, "{would_refuse:?}");
        assert_entry(&would_refuse[0], "reader", "write");

        let rig = make_rig(AuditSuccessRowsMode::All, observed_gate());
        rig.call("owner", "create", json!({"namespace": N}), intercepted)
            .await;
        assert!(entries(&rig.one_row("create").await, "would_refuse").is_empty());
    }
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn a_record_returned_by_id_is_recorded_with_its_parameter() {
    for intercepted in [false, true] {
        let rig = make_rig(AuditSuccessRowsMode::All, observed_gate());
        let result = rig
            .call("stranger", "get", json!({"id": RECORD}), intercepted)
            .await;
        assert_eq!(result["id"], RECORD, "the record is returned");
        let row = rig.one_row("get").await;
        assert!(
            entries(&row, "would_refuse").is_empty(),
            "{:?}",
            row.payload
        );
        let by_id = entries(&row, "would_refuse_by_id");
        assert_eq!(by_id.len(), 1, "{:?}", row.payload);
        assert_entry(&by_id[0], "stranger", "read");
        assert_eq!(by_id[0]["record_id"], RECORD);
        assert_eq!(by_id[0]["parameter"], "id");

        let rig = make_rig(AuditSuccessRowsMode::All, observed_gate());
        rig.call("reader", "get", json!({"id": RECORD}), intercepted)
            .await;
        assert!(entries(&rig.one_row("get").await, "would_refuse_by_id").is_empty());
    }
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn a_write_by_id_outside_the_write_list_is_applied_and_recorded() {
    for intercepted in [false, true] {
        let rig = make_rig(AuditSuccessRowsMode::All, observed_gate());
        rig.call("reader", "update", json!({"id": RECORD}), intercepted)
            .await;
        let by_id = entries(&rig.one_row("update").await, "would_refuse_by_id");
        assert_eq!(by_id.len(), 1, "{by_id:?}");
        assert_entry(&by_id[0], "reader", "write");
        assert_eq!(by_id[0]["parameter"], "id");

        let rig = make_rig(AuditSuccessRowsMode::All, observed_gate());
        rig.call("owner", "update", json!({"id": RECORD}), intercepted)
            .await;
        assert!(entries(&rig.one_row("update").await, "would_refuse_by_id").is_empty());
    }
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn a_reduced_audit_policy_keeps_a_row_that_carries_a_binding_record() {
    for intercepted in [false, true] {
        let rig = make_rig(AuditSuccessRowsMode::Reduced, observed_gate());
        rig.call("stranger", "whoami", json!({"namespace": N}), intercepted)
            .await;
        let would_refuse = entries(&rig.one_row("whoami").await, "would_refuse");
        assert_eq!(would_refuse.len(), 1, "{would_refuse:?}");

        // Control: the same omitted verb with nothing to record keeps no row.
        let rig = make_rig(AuditSuccessRowsMode::Reduced, observed_gate());
        rig.call("reader", "whoami", json!({"namespace": N}), intercepted)
            .await;
        assert!(rig.audit_rows("whoami").await.is_empty());
    }
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn without_bindings_no_row_carries_a_binding_record() {
    let plain = || CallerEnrollmentGate::new(ACTORS.map(String::from).to_vec(), false);
    assert_eq!(
        plain()
            .with_namespace_bindings(None)
            .configuration_fingerprint(),
        plain().configuration_fingerprint()
    );
    assert_ne!(
        observed_gate().configuration_fingerprint(),
        plain().configuration_fingerprint()
    );
    for intercepted in [false, true] {
        for (verb, args) in [
            ("list", json!({"namespace": N})),
            ("create", json!({"namespace": N})),
            ("get", json!({"id": RECORD})),
            ("update", json!({"id": RECORD})),
        ] {
            let rig = make_rig(
                AuditSuccessRowsMode::All,
                plain().with_namespace_bindings(None),
            );
            rig.call("stranger", verb, args, intercepted).await;
            let row = rig.one_row(verb).await;
            for key in ["would_refuse", "would_refuse_by_id"] {
                assert!(row.payload.get(key).is_none(), "{verb}: {:?}", row.payload);
            }
        }
    }
}
