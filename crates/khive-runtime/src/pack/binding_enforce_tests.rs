//! Enforce-mode namespace bindings through dispatch (ADR-007 points 3 to 6).

use super::*;
use async_trait::async_trait;
use khive_gate::{CallerEnrollmentGate, NamespaceBinding, NamespaceBindingMode, NamespaceBindings};
use khive_storage::{EventFilter, PageRequest};
use khive_types::{HandlerDef, Pack, VerbCategory, Visibility};
use serde_json::json;

use crate::pack::{
    AuditSuccessRowsMode, PackRuntime, RequestIdentity, RequestScope, VerbRegistry,
    VerbRegistryBuilder,
};
use crate::runtime::NamespaceToken;
use crate::{KhiveRuntime, RuntimeConfig};

const N: &str = "private-a";
const RECORD: &str = "0d3c9a52-1f4e-4b7a-9a21-6c2f0e8b4d17";
/// A verb whose handler also reads the caller's default read set.
const WIDE: &str = "wide";
/// A declared verb whose handler dispatches `list` with no namespace, from its own token.
const NEST: &str = "nest";

/// The identity the last `nest` handler dispatched its nested `list` with.
static NESTED: std::sync::Mutex<Option<RequestIdentity>> = std::sync::Mutex::new(None);

const fn handler(name: &'static str) -> HandlerDef {
    HandlerDef {
        name,
        description: "binding enforce fixture",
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
    handler(WIDE),
    handler(NEST),
    handler("brain.auto_feedback"),
];

struct FixturePack;

impl Pack for FixturePack {
    const NAME: &'static str = "binding_enforce_fixture";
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
    fn reads_default_read_set(&self, verb: &str, _params: &Value) -> bool {
        verb == WIDE || verb == NEST
    }

    async fn dispatch(
        &self,
        verb: &str,
        _params: Value,
        registry: &VerbRegistry,
        token: &NamespaceToken,
    ) -> Result<Value, RuntimeError> {
        if verb == "brain.auto_feedback" {
            registry
                .authorize_brain_auto_feedback_member(token, json!({}), 0)
                .await?;
        }
        if verb == NEST {
            let nested = RequestIdentity::from_token(token);
            *NESTED.lock().unwrap() = Some(nested.clone());
            registry
                .dispatch_with_identity("list", json!({}), Some(nested))
                .await?;
        }
        Ok(match verb {
            "get" | "update" => json!({"id": RECORD, "namespace": N, "content": "x"}),
            _ => json!({"items": []}),
        })
    }
}

const ACTORS: [&str; 4] = ["stranger", "reader", "writer", "owner"];

fn bindings(mode: NamespaceBindingMode) -> Option<NamespaceBindings> {
    NamespaceBindings::new(
        Some(mode),
        vec![NamespaceBinding {
            namespace: N.into(),
            read: vec!["reader".into(), "owner".into()],
            write: vec!["owner".into()],
        }],
    )
    .unwrap()
}

fn gate(mode: NamespaceBindingMode) -> CallerEnrollmentGate {
    CallerEnrollmentGate::new(ACTORS.map(String::from).to_vec(), false)
        .with_namespace_bindings(bindings(mode))
}

struct Rig {
    _runtime: KhiveRuntime,
    store: Arc<dyn EventStore>,
    registry: VerbRegistry,
}

fn make_rig(mode: NamespaceBindingMode) -> Rig {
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
    builder.with_audit_success_rows_mode(AuditSuccessRowsMode::All);
    builder.register_trusted(FixturePack);
    let mut registry = builder.build().unwrap();
    registry.gate = Arc::new(gate(mode));
    Rig {
        _runtime: runtime,
        store,
        registry,
    }
}

fn identity(actor: &str, visible: &[&str]) -> RequestIdentity {
    RequestIdentity {
        namespace: "local".into(),
        actor_id: Some(actor.into()),
        visible_namespaces: visible.iter().map(|ns| (*ns).to_owned()).collect(),
        request_id: Some(7),
        ..RequestIdentity::default()
    }
}

impl Rig {
    async fn call(
        &self,
        actor: &str,
        visible: &[&str],
        verb: &str,
        args: Value,
        intercepted: bool,
    ) -> Result<Value, RuntimeError> {
        let identity = identity(actor, visible);
        let result = if intercepted {
            self.registry
                .dispatch_intercepted_with_metadata_and_disposition(
                    verb,
                    &args,
                    Some(&identity),
                    |_| async {
                        Ok(crate::pack::InterceptedDispatchResult::new(
                            json!({"id": RECORD, "namespace": N}),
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
        result.map_err(crate::error::DispatchError::into_source)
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
}

fn refusal(result: Result<Value, RuntimeError>) -> String {
    match result {
        Err(RuntimeError::PermissionDenied { reason, .. }) => reason,
        other => panic!("expected a gate denial, got {other:?}"),
    }
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn a_named_read_outside_the_read_list_is_refused_and_recorded() {
    for intercepted in [false, true] {
        let rig = make_rig(NamespaceBindingMode::Enforce);
        let reason = refusal(
            rig.call(
                "stranger",
                &[],
                "list",
                json!({"namespace": N}),
                intercepted,
            )
            .await,
        );
        assert_eq!(
            reason,
            "namespace_not_bound: stranger may not read \"private-a\""
        );
        let rows = rig.audit_rows("list").await;
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!(rows[0].outcome, EventOutcome::Denied);

        // Control: an actor in the read list lists the namespace.
        let rig = make_rig(NamespaceBindingMode::Enforce);
        rig.call("reader", &[], "list", json!({"namespace": N}), intercepted)
            .await
            .expect("a reader lists the namespace");
        let rows = rig.audit_rows("list").await;
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!(rows[0].outcome, EventOutcome::Success);
        assert!(rows[0].payload.get("would_refuse").is_none());
    }
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn a_named_write_outside_the_write_list_is_refused() {
    for intercepted in [false, true] {
        let rig = make_rig(NamespaceBindingMode::Enforce);
        let reason = refusal(
            rig.call(
                "reader",
                &[],
                "create",
                json!({"namespace": N}),
                intercepted,
            )
            .await,
        );
        assert_eq!(
            reason,
            "namespace_not_bound: reader may not write \"private-a\""
        );
        rig.call("owner", &[], "create", json!({"namespace": N}), intercepted)
            .await
            .expect("an owner writes the namespace");
    }
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn a_read_set_that_arrives_with_the_request_is_checked_per_call() {
    for intercepted in [false, true] {
        let rig = make_rig(NamespaceBindingMode::Enforce);
        let reason = refusal(
            rig.call("stranger", &[N], "list", json!({}), intercepted)
                .await,
        );
        assert_eq!(
            reason,
            "namespace_not_bound: stranger may not read \"private-a\""
        );
        // Controls: an actor in the list, and the same identity without the namespace.
        rig.call("reader", &[N], "list", json!({}), intercepted)
            .await
            .expect("a reader carries the namespace");
        rig.call("stranger", &[], "list", json!({}), intercepted)
            .await
            .expect("the identity without the namespace reads local");
    }
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn a_call_that_reads_the_default_set_is_checked_against_it() {
    let rig = make_rig(NamespaceBindingMode::Enforce);
    let reason = refusal(
        rig.call("stranger", &[N], WIDE, json!({"namespace": "other"}), false)
            .await,
    );
    assert_eq!(
        reason,
        "namespace_not_bound: stranger may not read \"private-a\""
    );
    // Control: a verb that reads the named namespace alone is admitted with the
    // same identity, and an actor in the list makes the wide call.
    rig.call(
        "stranger",
        &[N],
        "list",
        json!({"namespace": "other"}),
        false,
    )
    .await
    .expect("the named namespace alone is read");
    rig.call("reader", &[N], WIDE, json!({"namespace": "other"}), false)
        .await
        .expect("a reader reads its default set");
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn reads_and_writes_by_id_are_admitted_and_report_nothing() {
    for intercepted in [false, true] {
        for (actor, verb) in [("stranger", "get"), ("reader", "update")] {
            let rig = make_rig(NamespaceBindingMode::Enforce);
            let result = rig
                .call(actor, &[], verb, json!({"id": RECORD}), intercepted)
                .await
                .expect("by-id resolution is unchanged");
            assert_eq!(result["id"], RECORD);
            let rows = rig.audit_rows(verb).await;
            assert_eq!(rows.len(), 1, "{rows:?}");
            for key in ["would_refuse", "would_refuse_by_id"] {
                assert!(rows[0].payload.get(key).is_none(), "{:?}", rows[0].payload);
            }
            // Control: the same call under observe records the by-id reach.
            let rig = make_rig(NamespaceBindingMode::Observe);
            rig.call(actor, &[], verb, json!({"id": RECORD}), intercepted)
                .await
                .expect("observe admits");
            let rows = rig.audit_rows(verb).await;
            assert!(rows[0].payload.get("would_refuse_by_id").is_some());
        }
    }
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn a_feedback_member_is_checked_against_the_bindings() {
    // Through dispatch, the wrapper is refused before any member is checked.
    let rig = make_rig(NamespaceBindingMode::Enforce);
    let reason = refusal(
        rig.call(
            "stranger",
            &[],
            "brain.auto_feedback",
            json!({"namespace": N}),
            false,
        )
        .await,
    );
    assert!(
        reason.starts_with("namespace_not_bound: stranger may not read"),
        "{reason}"
    );

    // A member checked directly with a token that reads the bound namespace.
    for (actor, refused) in [("stranger", true), ("owner", false)] {
        let runtime = KhiveRuntime::new(RuntimeConfig {
            db_path: None,
            actor_id: Some(actor.into()),
            gate: Arc::new(khive_gate::AllowAllGate),
            ..RuntimeConfig::no_embeddings()
        })
        .unwrap();
        let token = runtime.authorize(Namespace::parse(N).unwrap()).unwrap();
        let outcome = rig
            .registry
            .authorize_brain_auto_feedback_member(&token, json!({}), 0)
            .await;
        match (refused, outcome) {
            (true, Err(RuntimeError::PermissionDenied { reason, .. })) => {
                assert!(
                    reason.starts_with("items[0]: namespace_not_bound: stranger may not read"),
                    "{reason}"
                );
            }
            (false, Ok(())) => {}
            (refused, other) => panic!("{actor}: refused={refused}, got {other:?}"),
        }
    }

    // Observe admits the wrapper and its member, and the wrapper's row carries
    // the reads and the write the member made in the same scope.
    let rig = make_rig(NamespaceBindingMode::Observe);
    rig.call(
        "stranger",
        &[],
        "brain.auto_feedback",
        json!({"namespace": N}),
        false,
    )
    .await
    .expect("observe admits the wrapper and its member");
    let rows = rig.audit_rows("brain.auto_feedback").await;
    assert_eq!(rows.len(), 1, "{rows:?}");
    let observed = rows[0]
        .payload
        .get("would_refuse")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    assert!(
        observed
            .iter()
            .any(|entry| entry["namespace"] == N && entry["access"] == "read"),
        "{observed:?}"
    );
}

/// A call under a request scope is checked like any other: a bound namespace in
/// `scope.read` is a read of it, and `scope.write` is the write.
#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn a_scoped_call_is_checked_against_the_bindings_of_its_set() {
    let rig = make_rig(NamespaceBindingMode::Enforce);
    let ns = |name: &str| Namespace::parse(name).unwrap();
    let reads_n = || RequestScope::new(ns("project"), vec![ns("project"), ns(N)], vec![]).unwrap();
    let writes_n = || RequestScope::new(ns(N), vec![ns(N)], vec![]).unwrap();
    let call = |verb: &'static str, actor: &'static str, scope: RequestScope| {
        rig.registry.dispatch_as_with_scope(
            verb,
            json!({}),
            crate::VerifiedActor::new(actor).unwrap(),
            scope,
        )
    };

    let error = call("list", "stranger", reads_n()).await.unwrap_err();
    assert!(
        error
            .to_string()
            .contains("namespace_not_bound: stranger may not read \"private-a\""),
        "{error}"
    );
    let error = call("create", "reader", writes_n()).await.unwrap_err();
    assert!(
        error
            .to_string()
            .contains("namespace_not_bound: reader may not write \"private-a\""),
        "{error}"
    );
    // Controls: actors in the lists make the same calls.
    call("list", "reader", reads_n())
        .await
        .expect("an actor in the read list reads the set");
    call("create", "owner", writes_n())
        .await
        .expect("an actor in both lists writes the namespace");
}

/// A gate that records the verb and read set of every request it is asked about
/// and decides as the enrollment gate it wraps.
#[derive(Debug)]
struct ReadSets {
    inner: CallerEnrollmentGate,
    seen: std::sync::Mutex<Vec<(String, Vec<String>)>>,
}

impl khive_gate::Gate for ReadSets {
    fn check(&self, req: &GateRequest) -> Result<GateDecision, khive_gate::GateError> {
        self.seen.lock().unwrap().push((
            req.verb.clone(),
            req.read_set
                .iter()
                .map(|namespace| namespace.as_str().to_owned())
                .collect(),
        ));
        self.inner.check(req)
    }
    fn would_refuse(&self, req: &GateRequest) -> Vec<khive_gate::WouldRefuse> {
        self.inner.would_refuse(req)
    }
    fn would_refuse_by_id(
        &self,
        req: &GateRequest,
        result: &Value,
    ) -> Vec<khive_gate::WouldRefuseById> {
        self.inner.would_refuse_by_id(req, result)
    }
}

impl ReadSets {
    fn of(&self, verb: &str) -> Vec<Vec<String>> {
        self.seen
            .lock()
            .unwrap()
            .iter()
            .filter(|(seen, _)| seen == verb)
            .map(|(_, read)| read.clone())
            .collect()
    }
}

fn recording_rig(mode: NamespaceBindingMode) -> (Rig, Arc<ReadSets>) {
    let mut rig = make_rig(mode);
    let gate = Arc::new(ReadSets {
        inner: gate(mode),
        seen: std::sync::Mutex::new(Vec::new()),
    });
    rig.registry.gate = gate.clone();
    (rig, gate)
}

/// Arm (vii): a declared verb called with `namespace=X` by an actor outside `N`'s
/// `read` list, with `N` in its default set, is refused and nests nothing, and
/// the dispatch it nests when admitted is itself checked by the gate.
#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn a_declared_verb_and_the_dispatch_it_nests_are_both_checked_against_the_bindings() {
    let outer = json!({"namespace": "other"});

    // Under enforce the outer call is refused, so it nests nothing.
    let (rig, seen) = recording_rig(NamespaceBindingMode::Enforce);
    *NESTED.lock().unwrap() = None;
    let reason = refusal(rig.call("stranger", &[N], NEST, outer.clone(), false).await);
    assert_eq!(
        reason,
        "namespace_not_bound: stranger may not read \"private-a\""
    );
    assert!(NESTED.lock().unwrap().is_none());
    assert!(seen.of("list").is_empty(), "{:?}", seen.of("list"));

    // Under observe the outer call runs, reading `N`, and the dispatch it nests
    // is put to the gate as a request of its own.
    let (observed, seen) = recording_rig(NamespaceBindingMode::Observe);
    *NESTED.lock().unwrap() = None;
    observed
        .call("stranger", &[N], NEST, outer.clone(), false)
        .await
        .expect("observe admits the declared call and its nested dispatch");
    let outer_read = seen.of(NEST);
    assert_eq!(outer_read.len(), 1, "{outer_read:?}");
    assert!(outer_read[0].contains(&N.to_owned()), "{outer_read:?}");
    assert!(NESTED.lock().unwrap().take().is_some());
    assert_eq!(seen.of("list").len(), 1, "{:?}", seen.of("list"));

    // Control: an actor in the list makes the declared call and its nested one
    // under enforce, and each is checked once.
    let (rig, seen) = recording_rig(NamespaceBindingMode::Enforce);
    *NESTED.lock().unwrap() = None;
    rig.call("reader", &[N], NEST, outer, false)
        .await
        .expect("a reader makes the declared call and its nested dispatch");
    assert!(NESTED.lock().unwrap().take().is_some());
    assert_eq!(seen.of(NEST).len(), 1, "{:?}", seen.of(NEST));
    assert_eq!(seen.of("list").len(), 1, "{:?}", seen.of("list"));
}

/// Arm (viii): `authorize_with_visibility` with `N` as an extra visible namespace
/// refuses an actor outside `N`'s `read` list, naming `N`.
#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn a_programmatic_mint_that_reads_a_bound_namespace_is_checked_against_the_bindings() {
    let runtime = |actor: &str| {
        KhiveRuntime::new(RuntimeConfig {
            db_path: None,
            actor_id: Some(actor.into()),
            gate: Arc::new(gate(NamespaceBindingMode::Enforce)),
            ..RuntimeConfig::no_embeddings()
        })
        .unwrap()
    };
    let n = Namespace::parse(N).unwrap();
    match runtime("stranger").authorize_with_visibility(Namespace::local(), vec![n.clone()]) {
        Err(RuntimeError::PermissionDenied { reason, .. }) => assert_eq!(
            reason,
            "visibility namespace \"private-a\" denied: namespace_not_bound: stranger may not read \"private-a\""
        ),
        other => panic!("expected a gate denial, got {other:?}"),
    }
    // Control: an actor in the read list mints the token, and it reads N.
    let token = runtime("reader")
        .authorize_with_visibility(Namespace::local(), vec![n.clone()])
        .expect("a reader mints a token that reads the namespace");
    assert!(token.visible_namespaces().contains(&n));
}
