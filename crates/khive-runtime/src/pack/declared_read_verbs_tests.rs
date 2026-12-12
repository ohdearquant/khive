//! ADR-007 declared verbs: a pack lists, beside its handler table, the public verbs that keep
//! the caller's default read set when a call names a namespace. Registration checks the list;
//! dispatch writes the named namespace, reads the default set beside it and tells the Gate.
use super::*;
use serde_json::json;
use std::sync::Mutex;

const DECLARED: &str = "probe.declared";
const PLAIN: &str = "probe.plain";
const NESTED: &str = "probe.nested";

const fn handler(name: &'static str, visibility: Visibility) -> HandlerDef {
    HandlerDef {
        name,
        description: "declared-read probe",
        visibility,
        category: VerbCategory::Assertive,
        params: &[],
    }
}

const HANDLERS: &[HandlerDef] = &[
    handler(DECLARED, Visibility::Verb),
    handler(PLAIN, Visibility::Verb),
    handler(NESTED, Visibility::Verb),
    handler("probe.inner", Visibility::Subhandler),
];

#[derive(Clone, Copy)]
struct ProbePack {
    declared: &'static [&'static str],
}

const PROBE: ProbePack = ProbePack {
    declared: &[DECLARED, NESTED],
};

#[async_trait]
impl PackRuntime for ProbePack {
    fn name(&self) -> &str {
        "probe"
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
        self.declared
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
        Ok(scope(token))
    }
}

fn sorted(list: &[Namespace]) -> Vec<String> {
    let mut names: Vec<String> = list.iter().map(|ns| ns.as_str().to_owned()).collect();
    names.sort();
    names
}

fn scope(token: &NamespaceToken) -> Value {
    json!({
        "write": token.namespace().as_str(),
        "read": sorted(token.visible_namespaces()),
        "default": sorted(token.default_visible_namespaces()),
    })
}

/// Records what the Gate was asked, and refuses a declared read when told to.
#[derive(Debug, Default)]
struct SeenGate {
    seen: Mutex<Vec<(String, String, bool)>>,
    refuse_declared: bool,
}

impl SeenGate {
    fn seen(&self) -> Vec<(String, String, bool)> {
        self.seen.lock().unwrap().clone()
    }
}

impl khive_gate::Gate for SeenGate {
    fn check(&self, req: &GateRequest) -> Result<GateDecision, khive_gate::GateError> {
        let declared = req.context.declared_default_read;
        self.seen.lock().unwrap().push((
            req.verb.clone(),
            req.namespace.as_str().to_owned(),
            declared,
        ));
        if self.refuse_declared && declared {
            return Ok(GateDecision::deny("declared read refused by policy"));
        }
        Ok(GateDecision::allow())
    }
}

fn seen(verb: &str, namespace: &str, declared: bool) -> (String, String, bool) {
    (verb.to_owned(), namespace.to_owned(), declared)
}

fn registry(gate: Arc<SeenGate>) -> VerbRegistry {
    let mut builder = VerbRegistryBuilder::new();
    builder.with_gate(gate);
    builder.with_visible_namespaces(vec![Namespace::parse("shared").unwrap()]);
    builder.register_boxed(Box::new(PROBE));
    builder.build().expect("registry")
}

fn refusal(pack: ProbePack) -> String {
    let mut builder = VerbRegistryBuilder::new();
    builder.register_boxed(Box::new(pack));
    match builder.build() {
        Err(RuntimeError::InvalidInput(message)) => message,
        Err(other) => panic!("expected a declaration refusal, got {other:?}"),
        Ok(_) => panic!("registration accepted {:?}", pack.declared),
    }
}

#[test]
fn registration_refuses_a_name_that_is_not_one_of_the_packs_own_public_verbs() {
    // Unknown to the pack, another pack's verb, and the pack's own internal subhandler.
    const UNOWNED: [&[&str]; 3] = [&["probe.missing"], &["memory.recall"], &["probe.inner"]];
    for declared in UNOWNED {
        let name = declared[0];
        let message = refusal(ProbePack { declared });
        assert!(
            message.contains("\"probe\"")
                && message.contains(&format!("{name:?}"))
                && message.contains("not one of its own public verbs"),
            "{message}"
        );
    }
}

#[test]
fn registration_refuses_a_name_listed_twice() {
    let message = refusal(ProbePack {
        declared: &[DECLARED, PLAIN, DECLARED],
    });
    assert!(
        message.contains("\"probe\"")
            && message.contains("\"probe.declared\"")
            && message.contains("more than once"),
        "{message}"
    );
}

#[test]
fn registration_keeps_the_packs_own_public_verbs_listed_once() {
    let registry = registry(Arc::new(SeenGate::default()));
    assert_eq!(registry.default_read_verbs(), vec![DECLARED, NESTED]);
}

#[test]
fn a_disabled_verb_is_not_listed_as_declared() {
    let mut builder = VerbRegistryBuilder::new();
    builder.with_disabled_verbs("probe", &[DECLARED.to_string()]);
    builder.register_boxed(Box::new(PROBE));
    let registry = builder.build().expect("registry");
    assert_eq!(registry.default_read_verbs(), vec![NESTED]);
}

#[tokio::test]
async fn a_declared_verb_named_with_a_namespace_writes_it_and_reads_the_default_set_beside_it() {
    let gate = Arc::new(SeenGate::default());
    let registry = registry(gate.clone());
    let scope = registry
        .dispatch(DECLARED, json!({"namespace": "team"}))
        .await
        .expect("dispatch");
    assert_eq!(scope["write"], "team");
    assert_eq!(scope["read"], json!(["local", "shared", "team"]));
    assert_eq!(scope["default"], json!(["local", "shared"]));
    assert_eq!(gate.seen(), vec![seen(DECLARED, "team", true)]);
}

#[tokio::test]
async fn an_undeclared_verb_named_with_a_namespace_reads_that_namespace_alone() {
    let gate = Arc::new(SeenGate::default());
    let registry = registry(gate.clone());
    let scope = registry
        .dispatch(PLAIN, json!({"namespace": "team"}))
        .await
        .expect("dispatch");
    assert_eq!(scope["write"], "team");
    assert_eq!(scope["read"], json!(["team"]));
    assert_eq!(scope["default"], json!(["local", "shared"]));
    assert_eq!(gate.seen(), vec![seen(PLAIN, "team", false)]);
}

#[tokio::test]
async fn a_declared_verb_called_without_a_namespace_takes_the_default_path() {
    let gate = Arc::new(SeenGate::default());
    let registry = registry(gate.clone());
    let scope = registry
        .dispatch(DECLARED, json!({}))
        .await
        .expect("dispatch");
    assert_eq!(scope["write"], "local");
    assert_eq!(scope["read"], json!(["local", "shared"]));
    let calls = gate.seen();
    assert_eq!(calls.len(), 1);
    assert!(!calls[0].2, "{calls:?}");
}

#[tokio::test]
async fn a_per_request_identity_bounds_the_default_set_a_declared_verb_reads() {
    let registry = registry(Arc::new(SeenGate::default()));
    let identity = RequestIdentity {
        namespace: "local".to_owned(),
        visible_namespaces: vec!["narrow".to_owned()],
        ..RequestIdentity::default()
    };
    let scope = registry
        .dispatch_with_identity(DECLARED, json!({"namespace": "team"}), Some(identity))
        .await
        .expect("dispatch");
    assert_eq!(scope["write"], "team");
    assert_eq!(scope["read"], json!(["local", "narrow", "team"]));
    assert_eq!(scope["default"], json!(["local", "narrow"]));
}

#[tokio::test]
async fn a_gate_refusal_of_the_declared_read_refuses_the_whole_call() {
    let gate = Arc::new(SeenGate {
        refuse_declared: true,
        ..SeenGate::default()
    });
    let registry = registry(gate.clone());
    let error = registry
        .dispatch(DECLARED, json!({"namespace": "team"}))
        .await
        .expect_err("the gate refuses the declared read");
    assert!(
        matches!(error, RuntimeError::PermissionDenied { .. }),
        "{error:?}"
    );
    // The same Gate admits the verb on the default path and an undeclared verb that names
    // the namespace, so the refusal above is the declared read's alone.
    registry
        .dispatch(DECLARED, json!({}))
        .await
        .expect("default path");
    registry
        .dispatch(PLAIN, json!({"namespace": "team"}))
        .await
        .expect("undeclared verb");
}

#[tokio::test]
async fn a_verb_the_declared_verb_dispatches_keeps_its_scope() {
    let gate = Arc::new(SeenGate::default());
    let registry = registry(gate.clone());
    let scope = registry
        .dispatch(NESTED, json!({"namespace": "team"}))
        .await
        .expect("dispatch");
    assert_eq!(scope["write"], "team");
    assert_eq!(scope["read"], json!(["local", "shared", "team"]));
    assert_eq!(
        gate.seen(),
        vec![seen(NESTED, "team", true), seen(PLAIN, "team", true)]
    );
}

#[tokio::test]
async fn a_verb_an_undeclared_verb_dispatches_keeps_the_named_namespace_alone() {
    let gate = Arc::new(SeenGate::default());
    let mut builder = VerbRegistryBuilder::new();
    builder.with_gate(gate.clone());
    builder.with_visible_namespaces(vec![Namespace::parse("shared").unwrap()]);
    builder.register_boxed(Box::new(ProbePack {
        declared: &[DECLARED],
    }));
    let registry = builder.build().expect("registry");
    let scope = registry
        .dispatch(NESTED, json!({"namespace": "team"}))
        .await
        .expect("dispatch");
    assert_eq!(scope["write"], "team");
    assert_eq!(scope["read"], json!(["team"]));
    assert_eq!(
        gate.seen(),
        vec![seen(NESTED, "team", false), seen(PLAIN, "team", false)]
    );
}

#[test]
fn help_marks_the_declared_verbs_and_only_them() {
    let registry = registry(Arc::new(SeenGate::default()));
    let declared = registry.describe_verb(DECLARED).expect("help");
    assert_eq!(declared["reads_default_set"], true);
    let plain = registry.describe_verb(PLAIN).expect("help");
    assert!(plain.get("reads_default_set").is_none(), "{plain}");
}

#[test]
fn the_gate_context_flag_is_absent_from_the_serialized_form_until_set() {
    let off = serde_json::to_value(khive_gate::GateContext::default()).unwrap();
    assert!(off.get("declared_default_read").is_none(), "{off}");
    let on = serde_json::to_value(khive_gate::GateContext {
        declared_default_read: true,
        ..khive_gate::GateContext::default()
    })
    .unwrap();
    assert_eq!(on["declared_default_read"], true);
    let parsed: khive_gate::GateContext = serde_json::from_value(json!({})).unwrap();
    assert!(!parsed.declared_default_read);
}
