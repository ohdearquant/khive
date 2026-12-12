//! ADR-007: every Gate request names the namespace the call writes and the namespaces it
//! reads, taken from the token the runtime mints before it asks the Gate.
use super::*;
use crate::RuntimeConfig;
use serde_json::json;
use std::sync::Mutex;

const DECLARED: &str = "scope.declared";
const PLAIN: &str = "scope.plain";
const NESTED: &str = "scope.nested";
const ELSEWHERE: &str = "scope.elsewhere";
const WIDE: &str = "scope.wide";
const ACTOR: &str = "fixture-actor";

const fn handler(name: &'static str) -> HandlerDef {
    HandlerDef {
        name,
        description: "gate scope probe",
        visibility: Visibility::Verb,
        category: VerbCategory::Assertive,
        params: &[],
    }
}

const HANDLERS: &[HandlerDef] = &[
    handler(DECLARED),
    handler(PLAIN),
    handler(NESTED),
    handler(ELSEWHERE),
    handler(WIDE),
];

fn ns(name: &str) -> Namespace {
    Namespace::parse(name).unwrap()
}

fn names(list: &[Namespace]) -> Vec<String> {
    let mut names: Vec<String> = list.iter().map(|ns| ns.as_str().to_owned()).collect();
    names.sort();
    names
}

struct ScopePack;

#[async_trait]
impl PackRuntime for ScopePack {
    fn name(&self) -> &str {
        "scope"
    }
    fn note_kinds(&self) -> &'static [&'static str] {
        &[]
    }
    fn entity_kinds(&self) -> &'static [&'static str] {
        &[]
    }
    fn handlers(&self) -> &'static [HandlerDef] {
        HANDLERS
    }
    fn default_read_verbs(&self) -> &'static [&'static str] {
        &[DECLARED, NESTED]
    }
    fn write_namespace(&self, verb: &str, _: &Value, _: &NamespaceToken) -> Option<Namespace> {
        (verb == ELSEWHERE).then(|| ns("fixture-elsewhere"))
    }
    fn reads_default_read_set(&self, verb: &str, params: &Value) -> bool {
        verb == WIDE && params.get("wide") == Some(&json!(true))
    }
    async fn dispatch(
        &self,
        verb: &str,
        _: Value,
        registry: &VerbRegistry,
        token: &NamespaceToken,
    ) -> Result<Value, RuntimeError> {
        if verb == NESTED {
            return registry.dispatch_in_scope(PLAIN, json!({}), token).await;
        }
        Ok(json!({"read": names(token.visible_namespaces())}))
    }
}

/// One Gate consultation: the verb, the write namespace and the sorted read set.
type Seen = (String, Option<String>, Vec<String>);

#[derive(Debug, Default)]
struct ScopeGate {
    seen: Mutex<Vec<Seen>>,
}

impl ScopeGate {
    fn take(&self) -> Vec<Seen> {
        std::mem::take(&mut *self.seen.lock().unwrap())
    }
}

impl khive_gate::Gate for ScopeGate {
    fn check(&self, req: &GateRequest) -> Result<GateDecision, khive_gate::GateError> {
        self.seen.lock().unwrap().push((
            req.verb.clone(),
            req.write_namespace
                .as_ref()
                .map(|ns| ns.as_str().to_owned()),
            names(&req.read_set),
        ));
        Ok(GateDecision::allow())
    }
}

fn seen(verb: &str, write: Option<&str>, read: &[&str]) -> Seen {
    (
        verb.to_owned(),
        write.map(str::to_owned),
        read.iter().map(|name| (*name).to_owned()).collect(),
    )
}

fn registry(gate: Arc<ScopeGate>) -> VerbRegistry {
    let mut builder = VerbRegistryBuilder::new();
    builder.with_gate(gate);
    builder.with_actor_id(Some(ACTOR.to_owned()));
    builder.with_visible_namespaces(vec![ns("shared")]);
    builder.register_boxed(Box::new(ScopePack));
    builder.build().expect("registry")
}

const DEFAULT_SET: &[&str] = &[ACTOR, "local", "shared"];

#[tokio::test]
async fn the_default_path_writes_local_and_reads_the_default_set() {
    let gate = Arc::new(ScopeGate::default());
    let result = registry(gate.clone())
        .dispatch(PLAIN, json!({}))
        .await
        .expect("dispatch");
    assert_eq!(gate.take(), vec![seen(PLAIN, Some("local"), DEFAULT_SET)]);
    assert_eq!(
        result["read"],
        json!(DEFAULT_SET),
        "the handler's token reads what the Gate was told"
    );
}

#[tokio::test]
async fn a_named_namespace_is_written_and_read_alone_by_an_undeclared_verb() {
    let gate = Arc::new(ScopeGate::default());
    let result = registry(gate.clone())
        .dispatch(PLAIN, json!({"namespace": "team"}))
        .await
        .expect("dispatch");
    assert_eq!(gate.take(), vec![seen(PLAIN, Some("team"), &["team"])]);
    assert_eq!(result["read"], json!(["team"]));
}

#[tokio::test]
async fn a_declared_verb_reads_the_default_set_beside_the_named_namespace() {
    let gate = Arc::new(ScopeGate::default());
    let result = registry(gate.clone())
        .dispatch(DECLARED, json!({"namespace": "team"}))
        .await
        .expect("dispatch");
    let read = [ACTOR, "local", "shared", "team"];
    assert_eq!(gate.take(), vec![seen(DECLARED, Some("team"), &read)]);
    assert_eq!(result["read"], json!(read));
}

#[tokio::test]
async fn a_nested_dispatch_carries_the_outer_tokens_set() {
    let gate = Arc::new(ScopeGate::default());
    let result = registry(gate.clone())
        .dispatch(NESTED, json!({"namespace": "team"}))
        .await
        .expect("dispatch");
    let read = [ACTOR, "local", "shared", "team"];
    assert_eq!(
        gate.take(),
        vec![
            seen(NESTED, Some("team"), &read),
            seen(PLAIN, Some("team"), &read)
        ]
    );
    assert_eq!(result["read"], json!(read));
}

#[tokio::test]
async fn a_pack_that_writes_elsewhere_names_that_namespace_to_the_gate() {
    let gate = Arc::new(ScopeGate::default());
    let registry = registry(gate.clone());
    registry
        .dispatch(ELSEWHERE, json!({}))
        .await
        .expect("dispatch");
    registry
        .dispatch(ELSEWHERE, json!({"namespace": "team"}))
        .await
        .expect("dispatch");
    assert_eq!(
        gate.take(),
        vec![
            seen(ELSEWHERE, Some("fixture-elsewhere"), DEFAULT_SET),
            seen(ELSEWHERE, Some("fixture-elsewhere"), &["team"])
        ]
    );
}

#[tokio::test]
async fn a_call_that_reads_the_default_set_names_it_to_the_gate() {
    let gate = Arc::new(ScopeGate::default());
    let registry = registry(gate.clone());
    let result = registry
        .dispatch(WIDE, json!({"namespace": "team", "wide": true}))
        .await
        .expect("dispatch");
    // Control: the same verb with arguments that read only the named namespace.
    registry
        .dispatch(WIDE, json!({"namespace": "team"}))
        .await
        .expect("dispatch");
    assert_eq!(
        gate.take(),
        vec![
            seen(WIDE, Some("team"), &[ACTOR, "local", "shared", "team"]),
            seen(WIDE, Some("team"), &["team"]),
        ]
    );
    // The handler's token still lists the named namespace alone.
    assert_eq!(result["read"], json!(["team"]));
    // On the default path the whole read set is the visible set already.
    registry
        .dispatch(WIDE, json!({"wide": true}))
        .await
        .expect("dispatch");
    assert_eq!(gate.take(), vec![seen(WIDE, Some("local"), DEFAULT_SET)]);
}

#[tokio::test]
async fn an_intercepted_call_names_the_scope_of_the_token_it_is_handed() {
    let gate = Arc::new(ScopeGate::default());
    let registry = registry(gate.clone());
    let handed = Arc::new(Mutex::new(Vec::new()));
    let record = handed.clone();
    registry
        .dispatch_intercepted_with_token_and_disposition(PLAIN, &json!({}), None, |token| {
            *record.lock().unwrap() = names(token.visible_namespaces());
            async move { Ok(InterceptedDispatchResult::new(json!({}), ())) }
        })
        .await
        .expect("intercepted dispatch");
    let checked = gate.take();
    assert_eq!(checked.len(), 1, "{checked:?}");
    assert_eq!(checked[0].0, PLAIN);
    assert_eq!(checked[0].1.as_deref(), Some("local"));
    assert_eq!(checked[0].2, *handed.lock().unwrap());
    assert!(!checked[0].2.is_empty());
}

#[tokio::test]
async fn every_check_made_with_a_callers_token_carries_that_tokens_scope() {
    let gate = Arc::new(ScopeGate::default());
    let runtime = KhiveRuntime::new(RuntimeConfig {
        db_path: None,
        gate: gate.clone(),
        ..RuntimeConfig::default()
    })
    .expect("runtime");
    let registry = registry(gate.clone());

    // Programmatic mints: the primary is a write and a read, each extra a read only.
    let token = runtime
        .authorize_with_visibility(ns("team"), vec![ns("shared")])
        .expect("mint");
    runtime.authorize(ns("team")).expect("mint");
    registry.authorize_namespace(ns("team")).expect("authorize");
    assert_eq!(
        gate.take(),
        vec![
            seen("authorize", Some("team"), &["team"]),
            seen("authorize.visible", None, &["shared"]),
            seen("authorize", Some("team"), &["team"]),
            seen("authorize", Some("team"), &["team"]),
        ]
    );

    // Checks a handler makes on the caller's behalf carry the caller token's scope.
    let scope = ["shared", "team"];
    assert!(registry.allows_note_key_disclosure(&token, "memory", "key"));
    assert!(registry.allows_entity_key_disclosure(&token, "concept"));
    registry
        .authorize_effective_kg_read(&token, "get", json!({}), uuid::Uuid::nil())
        .await
        .expect("effective read");
    registry
        .authorize_brain_auto_feedback_member(&token, json!({}), 0)
        .await
        .expect("feedback member");
    registry
        .authorize_canonical_changeset(&token, "delta")
        .await
        .expect("changeset");
    runtime
        .authorize_mailbox_view(&token, "list", None, &json!({}))
        .expect("mailbox view");
    assert_eq!(
        gate.take(),
        vec![
            seen("list", Some("team"), &scope),
            seen("list", Some("team"), &scope),
            seen("get", Some("team"), &scope),
            seen("brain.auto_feedback", Some("team"), &scope),
            seen("apply_changeset", Some("team"), &scope),
            seen("list", Some("team"), &scope),
        ]
    );

    // A canonical constituent runs on a token that writes and reads its own namespace.
    let constituent = registry
        .authorize_canonical_operation(
            &token,
            "create",
            json!({"namespace": "other"}),
            uuid::Uuid::nil(),
        )
        .await
        .expect("constituent");
    assert_eq!(names(constituent.visible_namespaces()), vec!["other"]);
    assert_eq!(gate.take(), vec![seen("create", Some("other"), &["other"])]);
}
