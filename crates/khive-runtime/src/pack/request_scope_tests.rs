//! ADR-007, a read set chosen per request by a verified host: a call made through
//! `dispatch_as_with_scope` reads exactly the scope's read set, writes its write namespace
//! when it names none, refuses a named namespace outside the set before the Gate, and keeps
//! the scope across nested dispatch. A visible namespace that does not parse refuses the
//! call on the ordinary, intercepted and search paths.
use super::*;
use crate::error::DispatchError;
use serde_json::json;
use std::sync::Mutex;

const PROBE: &str = "rs.probe";
const NESTED: &str = "rs.nested";
const IN_SCOPE: &str = "rs.in_scope";
const REMINTED: &str = "rs.reminted";
const SEARCH: &str = "search";
const HOST_ACTOR: &str = "host-actor";
const PROJECT: &str = "project-mem";
const SIBLING: &str = "project-kg";
const OUTSIDE: &str = "other-project";
const UNPARSEABLE: &str = "not valid";

const fn handler(name: &'static str) -> HandlerDef {
    HandlerDef {
        name,
        description: "request scope probe",
        visibility: Visibility::Verb,
        category: VerbCategory::Assertive,
        params: &[],
    }
}

const HANDLERS: &[HandlerDef] = &[
    handler(PROBE),
    handler(NESTED),
    handler(IN_SCOPE),
    handler(REMINTED),
];
const SEARCH_HANDLERS: &[HandlerDef] = &[handler(SEARCH)];

fn ns(name: &str) -> Namespace {
    Namespace::parse(name).unwrap()
}

fn sorted(list: &[Namespace]) -> Vec<String> {
    let mut names: Vec<String> = list.iter().map(|ns| ns.as_str().to_owned()).collect();
    names.sort();
    names
}

/// What the handler's token says about the call.
fn report(token: &NamespaceToken) -> Value {
    json!({
        "namespace": token.namespace().as_str(),
        "read": sorted(token.visible_namespaces()),
        "default": sorted(token.default_visible_namespaces()),
        "caller": sorted(&token.caller_read_set()),
        "owned": sorted(token.owned_namespaces()),
        "verified": token.verified_actor(),
        "scoped": token.request_scope().is_some(),
    })
}

struct ProbePack;

#[async_trait]
impl PackRuntime for ProbePack {
    fn name(&self) -> &str {
        "rs"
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
    async fn dispatch(
        &self,
        verb: &str,
        params: Value,
        registry: &VerbRegistry,
        token: &NamespaceToken,
    ) -> Result<Value, RuntimeError> {
        let target = params.get("target").cloned().unwrap_or_else(|| json!({}));
        match verb {
            NESTED => {
                registry
                    .dispatch_with_identity(PROBE, target, Some(RequestIdentity::from_token(token)))
                    .await
            }
            IN_SCOPE => registry.dispatch_in_scope(PROBE, target, token).await,
            // As `memory.recall` does for a named namespace: re-mint the token for its own
            // namespace, then dispatch from the re-minted token.
            REMINTED => {
                let namespace = match params.get("remint").and_then(Value::as_str) {
                    Some(name) => Namespace::parse(name)
                        .map_err(|error| RuntimeError::InvalidInput(error.to_string()))?,
                    None => token.namespace().clone(),
                };
                let reminted = token.with_namespace(namespace);
                registry
                    .dispatch_with_identity(
                        PROBE,
                        target,
                        Some(RequestIdentity::from_token(&reminted)),
                    )
                    .await
            }
            _ => Ok(report(token)),
        }
    }
}

/// The owner of `search`, which only the kg pack may declare.
struct SearchPack;

#[async_trait]
impl PackRuntime for SearchPack {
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
        SEARCH_HANDLERS
    }
    async fn dispatch(
        &self,
        _: &str,
        _: Value,
        _: &VerbRegistry,
        token: &NamespaceToken,
    ) -> Result<Value, RuntimeError> {
        Ok(report(token))
    }
}

/// One Gate consultation: the verb, the request namespace, the write namespace and the
/// sorted read set.
type Seen = (String, String, Option<String>, Vec<String>);

#[derive(Debug, Default)]
struct CapturingGate {
    seen: Mutex<Vec<Seen>>,
}

impl CapturingGate {
    fn take(&self) -> Vec<Seen> {
        std::mem::take(&mut *self.seen.lock().unwrap())
    }
}

impl khive_gate::Gate for CapturingGate {
    fn check(&self, req: &GateRequest) -> Result<GateDecision, khive_gate::GateError> {
        self.seen.lock().unwrap().push((
            req.verb.clone(),
            req.namespace.as_str().to_owned(),
            req.write_namespace
                .as_ref()
                .map(|ns| ns.as_str().to_owned()),
            sorted(&req.read_set),
        ));
        Ok(GateDecision::allow())
    }
}

fn seen(verb: &str, namespace: &str, write: &str, read: &[&str]) -> Seen {
    (
        verb.to_owned(),
        namespace.to_owned(),
        Some(write.to_owned()),
        read.iter().map(|name| (*name).to_owned()).collect(),
    )
}

fn registry(gate: Arc<CapturingGate>) -> VerbRegistry {
    let mut builder = VerbRegistryBuilder::new();
    builder.with_gate(gate);
    builder.with_actor_id(Some("baked-actor".to_owned()));
    builder.with_visible_namespaces(vec![ns("shared")]);
    builder.register_boxed(Box::new(ProbePack));
    builder.register_boxed(Box::new(SearchPack));
    builder.build().expect("registry")
}

fn actor() -> VerifiedActor {
    VerifiedActor::new(HOST_ACTOR).unwrap()
}

/// The cloud case: a project's memory namespace written, its kg namespace read beside it.
fn project_scope() -> RequestScope {
    RequestScope::new(ns(PROJECT), vec![ns(PROJECT), ns(SIBLING)], vec![]).expect("scope")
}

fn invalid_input(error: RuntimeError) -> String {
    match error {
        RuntimeError::InvalidInput(message) => message,
        other => panic!("expected invalid input, got {other:?}"),
    }
}

#[tokio::test]
async fn a_scoped_call_reads_exactly_its_set_and_writes_its_write_namespace() {
    let gate = Arc::new(CapturingGate::default());
    let registry = registry(gate.clone());
    let result = registry
        .dispatch_as_with_scope(PROBE, json!({}), actor(), project_scope())
        .await
        .expect("scoped dispatch");
    assert_eq!(result["namespace"], PROJECT);
    assert_eq!(result["read"], json!([SIBLING, PROJECT]));
    assert_eq!(result["default"], json!([SIBLING, PROJECT]));
    assert_eq!(result["scoped"], true);
    assert_eq!(
        gate.take(),
        vec![seen(PROBE, PROJECT, PROJECT, &[SIBLING, PROJECT])],
        "the Gate is told the scope's read set and write namespace"
    );

    // Control: the same actor through `dispatch_as` reads the default set and writes `local`.
    let unscoped = registry
        .dispatch_as(PROBE, json!({}), actor())
        .await
        .expect("unscoped dispatch");
    assert_eq!(unscoped["namespace"], "local");
    assert_eq!(unscoped["read"], json!([HOST_ACTOR, "local", "shared"]));
    assert_eq!(unscoped["scoped"], false);
}

#[tokio::test]
async fn a_scope_that_breaks_a_rule_is_refused_before_anything_runs() {
    let refusals = [
        (ns(PROJECT), vec![], vec![], "read must not be empty"),
        (ns(OUTSIDE), vec![ns(PROJECT)], vec![], "is not in read"),
        (
            ns(PROJECT),
            vec![ns(PROJECT)],
            vec![ns(SIBLING)],
            "is not in read",
        ),
        (
            Namespace::local(),
            vec![Namespace::local()],
            vec![Namespace::local()],
            "`local`",
        ),
        (
            ns(PROJECT),
            vec![ns(PROJECT), ns(SIBLING)],
            vec![ns(SIBLING), ns(SIBLING)],
            "listed twice",
        ),
    ];
    for (write, read, owned, expected) in refusals {
        let message = invalid_input(RequestScope::new(write, read, owned).unwrap_err());
        assert!(message.contains(expected), "{message}");
    }

    let gate = Arc::new(CapturingGate::default());
    let registry = registry(gate.clone());
    let owns_the_actor = RequestScope::new(
        ns(PROJECT),
        vec![ns(PROJECT), ns(HOST_ACTOR)],
        vec![ns(HOST_ACTOR)],
    )
    .expect("the scope itself is well formed");
    let message = invalid_input(
        registry
            .dispatch_as_with_scope(PROBE, json!({}), actor(), owns_the_actor)
            .await
            .unwrap_err(),
    );
    assert!(message.contains("actor's own id"), "{message}");
    assert!(gate.take().is_empty(), "nothing ran");

    // Control: owned a distinct subset of read without `local` or the actor's id.
    let owns_the_sibling = RequestScope::new(
        ns(PROJECT),
        vec![ns(PROJECT), ns(SIBLING)],
        vec![ns(SIBLING)],
    )
    .expect("scope");
    let result = registry
        .dispatch_as_with_scope(PROBE, json!({}), actor(), owns_the_sibling)
        .await
        .expect("dispatch");
    assert_eq!(result["owned"], json!([SIBLING]));
    assert_eq!(gate.take().len(), 1);
}

#[test]
fn a_namespace_listed_twice_in_read_is_kept_once() {
    let scope = RequestScope::new(
        ns(PROJECT),
        vec![ns(PROJECT), ns(SIBLING), ns(PROJECT)],
        vec![],
    )
    .expect("scope");
    assert_eq!(scope.read(), &[ns(PROJECT), ns(SIBLING)]);
}

#[tokio::test]
async fn a_named_namespace_outside_the_set_is_refused_before_the_gate() {
    let gate = Arc::new(CapturingGate::default());
    let registry = registry(gate.clone());
    let message = invalid_input(
        registry
            .dispatch_as_with_scope(
                PROBE,
                json!({"namespace": OUTSIDE}),
                actor(),
                project_scope(),
            )
            .await
            .unwrap_err(),
    );
    assert!(message.contains(OUTSIDE), "{message}");
    assert!(gate.take().is_empty(), "the Gate is never asked");

    // Control: a member of the set is read and written alone, with the set beside it.
    let result = registry
        .dispatch_as_with_scope(
            PROBE,
            json!({"namespace": SIBLING}),
            actor(),
            project_scope(),
        )
        .await
        .expect("named member");
    assert_eq!(result["namespace"], SIBLING);
    assert_eq!(result["read"], json!([SIBLING]));
    assert_eq!(result["default"], json!([SIBLING, PROJECT]));
    assert_eq!(result["caller"], json!([SIBLING, PROJECT]));
    assert_eq!(
        gate.take(),
        vec![seen(PROBE, SIBLING, SIBLING, &[SIBLING, PROJECT])]
    );
}

#[tokio::test]
async fn a_scoped_call_marks_its_actor_verified_whatever_params_say() {
    let registry = registry(Arc::new(CapturingGate::default()));
    let result = registry
        .dispatch_as_with_scope(
            PROBE,
            json!({"actor": "spoofed-actor"}),
            actor(),
            project_scope(),
        )
        .await
        .expect("dispatch");
    assert_eq!(result["verified"], HOST_ACTOR);
}

#[tokio::test]
async fn nested_dispatch_keeps_the_scope() {
    let gate = Arc::new(CapturingGate::default());
    let registry = registry(gate.clone());
    for verb in [NESTED, IN_SCOPE] {
        let inner = registry
            .dispatch_as_with_scope(verb, json!({}), actor(), project_scope())
            .await
            .expect("nested dispatch");
        assert_eq!(inner["namespace"], PROJECT, "{verb}");
        assert_eq!(inner["read"], json!([SIBLING, PROJECT]), "{verb}");
        assert_eq!(inner["scoped"], true, "{verb}");

        let message = invalid_input(
            registry
                .dispatch_as_with_scope(
                    verb,
                    json!({"target": {"namespace": OUTSIDE}}),
                    actor(),
                    project_scope(),
                )
                .await
                .unwrap_err(),
        );
        assert!(message.contains(OUTSIDE), "{verb}: {message}");

        // Control: the nested call naming a member passes.
        let named = registry
            .dispatch_as_with_scope(
                verb,
                json!({"target": {"namespace": SIBLING}}),
                actor(),
                project_scope(),
            )
            .await
            .expect("nested named member");
        assert_eq!(named["namespace"], SIBLING, "{verb}");
        assert_eq!(named["default"], json!([SIBLING, PROJECT]), "{verb}");
    }
    // Per verb: the unnamed call and its nested call, the refused call's outer call (the
    // nested one is refused before the Gate), and the named call and its nested call.
    let seen = gate.take();
    assert_eq!(seen.len(), 10, "{seen:?}");
    for (verb, namespace, write, read) in seen {
        assert!(
            [PROJECT, SIBLING].contains(&namespace.as_str()),
            "{verb} asked the Gate about {namespace}"
        );
        assert!(
            write.as_deref().is_some_and(|write| write == namespace),
            "{verb} writes where its request names"
        );
        assert_eq!(read, [SIBLING, PROJECT], "{verb}");
    }
}

#[tokio::test]
async fn a_nested_call_from_a_reminted_token_keeps_the_scope() {
    let gate = Arc::new(CapturingGate::default());
    let registry = registry(gate.clone());
    for named in [None, Some(SIBLING)] {
        let params = match named {
            Some(namespace) => json!({"namespace": namespace}),
            None => json!({}),
        };
        let inner = registry
            .dispatch_as_with_scope(REMINTED, params, actor(), project_scope())
            .await
            .expect("nested dispatch from a reminted token");
        let expected = named.unwrap_or(PROJECT);
        assert_eq!(inner["namespace"], expected, "{expected}");
        assert_eq!(inner["scoped"], true, "{expected}");
        assert_eq!(inner["default"], json!([SIBLING, PROJECT]), "{expected}");
    }
    let seen = gate.take();
    assert_eq!(seen.len(), 4, "two outer and two nested calls: {seen:?}");
    for (verb, _, _, read) in seen {
        assert_eq!(read, [SIBLING, PROJECT], "{verb}");
    }

    // A token reminted for a namespace outside the set keeps the scope too, so the nested
    // call made from it is refused naming that namespace instead of running unscoped.
    let message = invalid_input(
        registry
            .dispatch_as_with_scope(
                REMINTED,
                json!({"remint": OUTSIDE}),
                actor(),
                project_scope(),
            )
            .await
            .unwrap_err(),
    );
    assert!(message.contains(OUTSIDE), "{message}");
    let seen = gate.take();
    assert_eq!(
        seen.len(),
        1,
        "only the outer call reached the Gate: {seen:?}"
    );

    // Control: with no scope the same nested call reads the default set.
    let unscoped = registry
        .dispatch_as(REMINTED, json!({}), actor())
        .await
        .expect("unscoped nested dispatch");
    assert_eq!(unscoped["scoped"], false);
    assert!(
        unscoped["read"]
            .as_array()
            .unwrap()
            .contains(&json!("local")),
        "{unscoped}"
    );
}

#[tokio::test]
async fn a_nested_call_naming_no_namespace_writes_where_its_token_writes() {
    let registry = registry(Arc::new(CapturingGate::default()));
    for verb in [NESTED, IN_SCOPE] {
        let inner = registry
            .dispatch_as_with_scope(
                verb,
                json!({"namespace": SIBLING}),
                actor(),
                project_scope(),
            )
            .await
            .expect("nested dispatch");
        assert_eq!(inner["namespace"], SIBLING, "{verb}");
        assert_eq!(inner["scoped"], true, "{verb}");
    }
}

#[test]
fn only_the_scoped_entry_and_from_token_carry_a_scope() {
    assert!(RequestIdentity::default().scope.is_none());
    let scoped = NamespaceToken::mint_with_visibility(
        ns(PROJECT),
        vec![ns(SIBLING)],
        crate::actor_identity::resolve_actor(Some(HOST_ACTOR)),
    )
    .with_request_scope(Some(project_scope()));
    assert_eq!(
        RequestIdentity::from_token(&scoped).request_scope(),
        Some(&project_scope())
    );
    assert_eq!(
        scoped.with_namespace(ns(SIBLING)).request_scope(),
        Some(&project_scope()),
        "a token reminted for a namespace in the set keeps the scope"
    );
    assert_eq!(
        scoped.with_namespace(ns(OUTSIDE)).request_scope(),
        Some(&project_scope()),
        "a token reminted for a namespace outside the set keeps the scope"
    );
    let unscoped = NamespaceToken::mint_with_visibility(
        ns(PROJECT),
        vec![],
        crate::actor_identity::resolve_actor(Some(HOST_ACTOR)),
    );
    assert!(RequestIdentity::from_token(&unscoped).scope.is_none());
}

fn identity_with_visible(visible: &[&str]) -> RequestIdentity {
    RequestIdentity {
        namespace: "local".to_owned(),
        actor_id: Some("frame-actor".to_owned()),
        visible_namespaces: visible.iter().map(|name| (*name).to_owned()).collect(),
        ..Default::default()
    }
}

#[tokio::test]
async fn a_visible_namespace_that_does_not_parse_refuses_the_call_on_every_path() {
    let gate = Arc::new(CapturingGate::default());
    let registry = registry(gate.clone());
    for visible in [&["shared", UNPARSEABLE][..], &["shared"][..]] {
        let refused = visible.contains(&UNPARSEABLE);
        let identity = identity_with_visible(visible);

        let ordinary = registry
            .dispatch_with_identity(PROBE, json!({}), Some(identity.clone()))
            .await;
        let intercepted = registry
            .dispatch_intercepted_with_token_and_disposition(
                PROBE,
                &json!({}),
                Some(&identity),
                |token| async move { Ok(InterceptedDispatchResult::new(report(&token), ())) },
            )
            .await
            .map(|result| result.result)
            .map_err(DispatchError::into_source);
        let search = registry
            .dispatch_search_with_registry_scope(
                &json!({}),
                Some(&identity),
                |_, token| async move { Ok(InterceptedDispatchResult::new(report(&token), ())) },
            )
            .await
            .expect("the fixture registers search")
            .map(|result| result.result)
            .map_err(DispatchError::into_source);

        for (path, outcome) in [
            ("ordinary", ordinary),
            ("intercepted", intercepted),
            ("search", search),
        ] {
            if refused {
                let message = invalid_input(outcome.unwrap_err());
                assert!(message.contains(UNPARSEABLE), "{path}: {message}");
            } else {
                // Control: the same identity without the entry passes, and reads the entry it kept.
                let result = outcome.unwrap_or_else(|error| panic!("{path}: {error:?}"));
                assert!(
                    result["read"]
                        .as_array()
                        .is_some_and(|read| read.contains(&json!("shared"))),
                    "{path}: {result}"
                );
            }
        }
        if refused {
            assert!(gate.take().is_empty(), "no refused call reached the Gate");
        } else {
            assert_eq!(gate.take().len(), 3);
        }
    }
}
