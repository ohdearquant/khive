//! The namespace an operator names on an invoking surface (`kkernel exec --namespace`) is
//! forwarded as the `namespace` argument of every operation that names none (ADR-007 Rule 0).
//! These tests dispatch the filled request through a verb registry whose default namespace is the
//! same one, as exec builds it, and read what the Gate was asked and what scope the handler got.

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use khive_mcp::request_text::fill_absent_namespace;
use khive_request::{parse_request, ArgValue, ExecutionMode};
use khive_runtime::pack::{
    HandlerDef, PackRuntime, VerbCategory, VerbRegistry, VerbRegistryBuilder, Visibility,
};
use khive_runtime::{
    Gate, GateDecision, GateError, GateRequest, Namespace, NamespaceToken, RuntimeError,
};
use serde_json::{json, Value};

const DECLARED: &str = "probe.declared";
const PLAIN: &str = "probe.plain";
const FLAG: &str = "team";

const fn handler(name: &'static str) -> HandlerDef {
    HandlerDef {
        name,
        description: "namespace fill probe",
        visibility: Visibility::Verb,
        category: VerbCategory::Assertive,
        params: &[],
    }
}

const HANDLERS: &[HandlerDef] = &[handler(DECLARED), handler(PLAIN)];

/// Answers every call with the scope its token carries.
struct ProbePack;

impl khive_types::Pack for ProbePack {
    const NAME: &'static str = "probe";
    const NOTE_KINDS: &'static [&'static str] = &[];
    const ENTITY_KINDS: &'static [&'static str] = &[];
    const HANDLERS: &'static [HandlerDef] = HANDLERS;
    const DEFAULT_READ_VERBS: &'static [&'static str] = &[DECLARED];
}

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
        &[DECLARED]
    }
    async fn dispatch(
        &self,
        _verb: &str,
        _params: Value,
        _registry: &VerbRegistry,
        token: &NamespaceToken,
    ) -> Result<Value, RuntimeError> {
        let mut read: Vec<String> = token
            .visible_namespaces()
            .iter()
            .map(|namespace| namespace.as_str().to_owned())
            .collect();
        read.sort();
        Ok(json!({"write": token.namespace().as_str(), "read": read}))
    }
}

/// Records the verb, the namespace and the declared-read flag of every Gate request.
#[derive(Debug, Default)]
struct SeenGate {
    seen: Mutex<Vec<(String, String, bool)>>,
}

impl SeenGate {
    fn take(&self) -> Vec<(String, String, bool)> {
        std::mem::take(&mut *self.seen.lock().unwrap())
    }
}

impl Gate for SeenGate {
    fn check(&self, req: &GateRequest) -> Result<GateDecision, GateError> {
        self.seen.lock().unwrap().push((
            req.verb.clone(),
            req.namespace.as_str().to_owned(),
            req.context.declared_default_read,
        ));
        Ok(GateDecision::allow())
    }
}

fn registry(gate: Arc<SeenGate>) -> VerbRegistry {
    let mut builder = VerbRegistryBuilder::new();
    builder.with_gate(gate);
    builder.with_default_namespace(FLAG);
    builder.with_visible_namespaces(vec![Namespace::parse("shared").unwrap()]);
    builder.register(ProbePack);
    builder.build().expect("registry")
}

fn params(args: &std::collections::BTreeMap<String, ArgValue>) -> Value {
    Value::Object(
        args.iter()
            .map(|(name, value)| {
                let value = value
                    .as_value()
                    .unwrap_or_else(|| panic!("{name} is not a concrete value"))
                    .clone();
                (name.clone(), value)
            })
            .collect(),
    )
}

/// Dispatches every operation of `ops` in order and returns each scope.
async fn dispatch_all(registry: &VerbRegistry, ops: &str) -> Vec<Value> {
    let request = parse_request(ops).expect("request parses");
    let mut scopes = Vec::new();
    for op in &request.ops {
        scopes.push(
            registry
                .dispatch(&op.tool, params(&op.args))
                .await
                .unwrap_or_else(|error| panic!("{}: {error}", op.tool)),
        );
    }
    scopes
}

fn seen(verb: &str, namespace: &str, declared: bool) -> (String, String, bool) {
    (verb.to_owned(), namespace.to_owned(), declared)
}

#[tokio::test]
async fn a_filled_operation_writes_the_namespace_the_gate_was_asked_about() {
    let gate = Arc::new(SeenGate::default());
    let registry = registry(gate.clone());
    let ops = "[probe.plain(), probe.declared()]";

    // Control, the behaviour the fill replaces: the Gate is asked about the flag's namespace
    // while the handler writes local.
    let unfilled = dispatch_all(&registry, ops).await;
    assert_eq!(unfilled[0]["write"], "local");
    assert_eq!(unfilled[1]["write"], "local");
    assert_eq!(
        gate.take(),
        vec![seen(PLAIN, FLAG, false), seen(DECLARED, FLAG, false)]
    );

    let filled = fill_absent_namespace(ops, FLAG).expect("fill");
    let scopes = dispatch_all(&registry, &filled).await;
    let asked = gate.take();
    assert_eq!(
        asked,
        vec![seen(PLAIN, FLAG, false), seen(DECLARED, FLAG, true)]
    );
    for (scope, (verb, namespace, _)) in scopes.iter().zip(&asked) {
        assert_eq!(scope["write"], namespace.as_str(), "{verb}: {scope}");
    }
    // An undeclared verb reads the named namespace alone.
    assert_eq!(scopes[0]["read"], json!([FLAG]));
}

#[tokio::test]
async fn a_declared_verb_keeps_its_default_read_set_under_the_flag() {
    let gate = Arc::new(SeenGate::default());
    let registry = registry(gate.clone());
    let filled = fill_absent_namespace("probe.declared()", FLAG).expect("fill");
    let scopes = dispatch_all(&registry, &filled).await;
    assert_eq!(scopes[0]["write"], FLAG);
    assert_eq!(scopes[0]["read"], json!(["local", "shared", FLAG]));
    assert_eq!(gate.take(), vec![seen(DECLARED, FLAG, true)]);
}

#[tokio::test]
async fn an_operations_own_namespace_wins_over_the_flag() {
    let gate = Arc::new(SeenGate::default());
    let registry = registry(gate.clone());
    let filled = fill_absent_namespace(
        r#"[probe.plain(namespace="other"), probe.plain(namespace="local"), probe.plain()]"#,
        FLAG,
    )
    .expect("fill");
    let scopes = dispatch_all(&registry, &filled).await;
    assert_eq!(scopes[0]["write"], "other");
    assert_eq!(scopes[1]["write"], "local");
    assert_eq!(scopes[2]["write"], FLAG);
    assert_eq!(
        gate.take(),
        vec![
            seen(PLAIN, "other", false),
            seen(PLAIN, "local", false),
            seen(PLAIN, FLAG, false),
        ]
    );
}

#[test]
fn the_fill_keeps_the_shape_of_the_request() {
    let ops =
        r#"[probe.plain() | probe.plain(note=$prev.write, namespace="other"), probe.declared()]"#;
    let original = parse_request(ops).expect("original parses");
    let filled = parse_request(&fill_absent_namespace(ops, FLAG).expect("fill"))
        .expect("filled request parses");
    assert_eq!(filled.mode, ExecutionMode::Parallel);
    assert_eq!(filled.mode, original.mode);
    assert_eq!(filled.ranges, original.ranges);
    let namespaces: Vec<&Value> = filled
        .ops
        .iter()
        .map(|op| op.args["namespace"].as_value().expect("namespace value"))
        .collect();
    assert_eq!(namespaces, [&json!(FLAG), &json!("other"), &json!(FLAG)]);
    assert!(filled.ops[1].args["note"].is_prev_ref());
    // Nothing but the namespace changed.
    for (before, after) in original.ops.iter().zip(&filled.ops) {
        let mut after = after.clone();
        if !before.args.contains_key("namespace") {
            after.args.remove("namespace");
        }
        assert_eq!(&after, before);
    }
}

#[test]
fn a_request_that_does_not_parse_is_refused() {
    assert!(fill_absent_namespace("probe.plain(", FLAG).is_err());
}
