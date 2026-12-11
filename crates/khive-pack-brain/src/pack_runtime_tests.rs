#![cfg(test)]
//! Preventive coverage: today's concrete BrainPack still shares the omitted defaults.
use super::BrainPackRuntime;
use khive_runtime::mounted_verb::MountedVerb;
use khive_runtime::{
    BackendId, ChannelIngestCapability, KhiveRuntime, Namespace, NamespaceToken, PackRuntime,
    RuntimeConfig, RuntimeError, VerbRegistry, VerbRegistryBuilder,
};
use serde_json::{json, Value};
use std::any::Any;
use std::sync::{Arc, Mutex};

// A test-time source-shape check, not a Rust parser or a compile-time trait check.
// Inventory actual method declarations; refuse block comments, raw/multiline strings,
// macros and qualified method headers rather than silently miss a new default method.
fn surface(source: &str, anchor: &str) -> std::collections::BTreeSet<String> {
    let body = source
        .split_once(anchor)
        .expect("source anchor")
        .1
        .split_once("\n}\n")
        .expect("scope end")
        .0;
    let mut methods = std::collections::BTreeSet::new();
    for line in body
        .lines()
        .filter(|line| !line.trim_start().starts_with("//"))
    {
        assert!(
            !line.contains("/*") && !line.contains("r#") && !line.contains("r\""),
            "unsupported lexical form"
        );
        let (mut quoted, mut escaped) = (false, false);
        let mut code = String::new();
        for c in line.chars() {
            if escaped {
                escaped = false;
                continue;
            }
            if quoted && c == '\\' {
                escaped = true;
                continue;
            }
            if c == '"' {
                quoted = !quoted;
                continue;
            }
            if !quoted {
                code.push(c);
            }
        }
        assert!(!quoted, "multiline string requires inventory review");
        let code = code
            .split_once("//")
            .map_or(code.as_str(), |(head, _)| head);
        let Some(header) = code.strip_prefix("    ").filter(|s| !s.starts_with(' ')) else {
            continue;
        };
        let name = header
            .strip_prefix("fn ")
            .or_else(|| header.strip_prefix("async fn "));
        if let Some(name) = name {
            let name = name.split_once('(').expect("method header").0;
            assert!(
                name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_'),
                "unsupported method spelling"
            );
            assert!(methods.insert(name.to_owned()), "duplicate method");
        } else {
            assert!(
                !header.contains("fn ") && !header.contains('!'),
                "unsupported method header"
            );
        }
    }
    assert!(!methods.is_empty(), "empty inventory");
    methods
}
const TRAIT_ANCHOR: &str = "pub trait PackRuntime: Send + Sync {";
const WRAPPER_ANCHOR: &str = "impl<P: khive_runtime::pack::PackRuntime>";

#[test]
fn forwarder_surface_tracks_the_actual_trait() {
    let contract = include_str!("../../khive-runtime/src/pack/traits.rs");
    let wrapper = include_str!("pack.rs");
    let expected = surface(contract, TRAIT_ANCHOR);
    assert_eq!(expected, surface(wrapper, WRAPPER_ANCHOR));
    let added = contract.replace(
        "    fn host_state(",
        "    fn added_default(&self) {}\n    fn host_state(",
    );
    assert_ne!(added, contract);
    assert_ne!(surface(&added, TRAIT_ANCHOR), expected);
    let missing = wrapper.replace(
        "    async fn warm(&self) {\n        self.0.warm().await\n    }\n",
        "",
    );
    assert_ne!(missing, wrapper);
    assert_ne!(surface(&missing, WRAPPER_ANCHOR), expected);
    let renamed = wrapper.replace("fn host_state(", "fn other_host_state(");
    assert_ne!(renamed, wrapper);
    assert_ne!(surface(&renamed, WRAPPER_ANCHOR), expected);
    let noise = "    // fn fake(&self) {}\n    /// fn documented(&self) {}\n        let text = \"fn fake(&self)\";\n    impl Inner {\n        fn nested(&self) {}\n    }\n";
    assert_eq!(
        surface(
            &wrapper.replace("    fn name", &format!("{noise}    fn name")),
            WRAPPER_ANCHOR
        ),
        expected
    );
    for unsupported in [
        "    unsafe fn extra(&self) {}\n",
        "    extern \"C\" fn extra(&self) {}\n",
        "    generated_methods!();\n",
        "    /*\n    fn fake(&self) {}\n    */\n",
        "    let s = \"multiline\n    fn fake(&self) {}\n    \";\n",
        "    let s = r#\"text\"#;\n",
        "    fn name(&self) {}\n",
    ] {
        let changed = wrapper.replace("    fn name", &format!("{unsupported}    fn name"));
        assert!(std::panic::catch_unwind(|| surface(&changed, WRAPPER_ANCHOR)).is_err());
    }
}

struct Probe<'a> {
    calls: Mutex<Vec<&'static str>>,
    state: Arc<u32>,
    context: Option<Arc<dyn khive_runtime::ContextContributor>>,
    runtime: &'a KhiveRuntime,
    registry: &'a VerbRegistry,
    token: &'a NamespaceToken,
}
impl Probe<'_> {
    fn hit(&self, name: &'static str) {
        self.calls.lock().unwrap().push(name);
    }
    fn runtime(&self, name: &'static str, runtime: &KhiveRuntime) {
        assert!(std::ptr::eq(runtime, self.runtime));
        self.hit(name);
    }
    fn request(&self, verb: &str, params: &Value, registry: &VerbRegistry, token: &NamespaceToken) {
        assert_eq!(verb, "probe.verb");
        assert_eq!(params, &json!({"argument": 7}));
        assert!(std::ptr::eq(registry, self.registry));
        assert!(std::ptr::eq(token, self.token));
    }
}

struct ContextProbe {
    seen: Mutex<Vec<(khive_runtime::ContextRequest, String)>>,
}

#[async_trait::async_trait]
impl khive_runtime::ContextContributor for ContextProbe {
    fn source_pack(&self) -> &'static str {
        "probe"
    }

    async fn contribute(
        &self,
        req: &khive_runtime::ContextRequest,
        token: &NamespaceToken,
    ) -> Result<Vec<khive_runtime::ContextSlice>, RuntimeError> {
        let namespace = token.namespace().as_str().to_owned();
        self.seen
            .lock()
            .unwrap()
            .push((req.clone(), namespace.clone()));
        tokio::task::yield_now().await;
        Ok(vec![khive_runtime::ContextSlice {
            source_pack: self.source_pack(),
            kind: "probe-note".into(),
            id: req.entity_ids[0].clone(),
            content: json!({
                "namespace": namespace,
                "query": req.query,
                "nested": [null, {"owned": true}]
            }),
            score: Some(1.75),
            score_semantics: khive_runtime::ScoreSemantics::Rerank,
        }])
    }
}

static PROBE_PROPERTY_POLICIES: [khive_types::NotePropertyPolicySpec; 2] = [
    khive_types::NotePropertyPolicySpec {
        kind: "probe-note",
        key: "derived",
        policy: khive_types::PropertyPolicy::Derived,
    },
    khive_types::NotePropertyPolicySpec {
        kind: "probe-note",
        key: "owner",
        policy: khive_types::PropertyPolicy::OwnerOnly,
    },
];
macro_rules! metadata_probes {
    ($($name:ident -> $ty:ty = $value:expr;)*) => {
        $(fn $name(&self) -> $ty { self.hit(stringify!($name)); $value })*
    };
}
macro_rules! registration_probes {
    ($($name:ident),*) => {
        $(fn $name(&self, runtime: &KhiveRuntime) { self.runtime(stringify!($name), runtime); })*
    };
}
#[async_trait::async_trait]
impl PackRuntime for Probe<'_> {
    metadata_probes! {
        name -> &str = "probe";
        note_kinds -> &'static [&'static str] = &["probe-note"];
        entity_kinds -> &'static [&'static str] = &["probe-entity"];
        brain_consumer_kinds -> &'static [&'static str] = &["probe-consumer"];
        handlers -> &'static [khive_runtime::HandlerDef] = &[];
        edge_rules -> &'static [khive_types::EdgeEndpointRule] = &[];
        entity_types -> &'static [khive_types::EntityTypeDef] = &[];
        requires -> &'static [&'static str] = &["probe-required"];
        note_kind_specs -> &'static [khive_runtime::NoteKindSpec] = &[];
        note_property_policies -> &'static [khive_types::NotePropertyPolicySpec] = &PROBE_PROPERTY_POLICIES;
        note_embedding_policies -> &'static [khive_types::NoteEmbeddingPolicySpec] = &[];
        schema_column_additions -> &'static [khive_types::PackColumnAddition] = &[];
        schema_table_replacements -> &'static [khive_types::PackTableReplacement] = &[];
        validation_rules -> &'static [khive_runtime::ValidationRule] = &[];
        registered_embedding_model_names -> Vec<String> = vec!["probe-model".into()];
        mounted_namespace -> Option<&str> = Some("probe-mount");
    }
    registration_probes! { register_embedders, register_entity_type_validator,
    register_note_mutation_hook, register_note_search_ann_provider, register_note_write_validator }
    fn host_state(&self) -> Option<Arc<dyn Any + Send + Sync>> {
        self.hit("host_state");
        Some(self.state.clone())
    }
    fn validate_config(&self) -> Result<(), RuntimeError> {
        self.hit("validate_config");
        Err(RuntimeError::InvalidInput("probe config".into()))
    }
    fn input_schema(&self, verb: &str) -> Option<Value> {
        self.hit("input_schema");
        Some(json!({"verb": verb}))
    }
    fn audit_subject_arg(&self, verb: &str) -> Option<&'static str> {
        self.hit("audit_subject_arg");
        match verb {
            "probe.subject" => Some("record"),
            "probe.alternate" => Some("other_record"),
            _ => None,
        }
    }
    fn write_namespace(
        &self,
        verb: &str,
        params: &Value,
        token: &NamespaceToken,
    ) -> Option<Namespace> {
        self.hit("write_namespace");
        assert!(std::ptr::eq(token, self.token));
        assert_eq!(params, &json!({"argument": 7}));
        (verb == "probe.elsewhere").then(|| Namespace::parse("probe-elsewhere").unwrap())
    }
    fn reads_default_read_set(&self, verb: &str, params: &Value) -> bool {
        self.hit("reads_default_read_set");
        assert_eq!(params, &json!({"argument": 7}));
        verb == "probe.elsewhere"
    }
    fn kind_hook(&self, kind: &str) -> Option<Arc<dyn khive_runtime::KindHook>> {
        self.hit("kind_hook");
        assert_eq!(kind, "probe-kind");
        None
    }
    fn context_contributor(&self) -> Option<Arc<dyn khive_runtime::ContextContributor>> {
        self.hit("context_contributor");
        self.context.clone()
    }
    fn accept_channel_ingest_capability(&self, _capability: ChannelIngestCapability) {
        self.hit("accept_channel_ingest_capability");
    }
    fn schema_plan(&self) -> khive_runtime::SchemaPlan {
        self.hit("schema_plan");
        khive_runtime::SchemaPlan {
            pack: "probe",
            statements: &["probe ddl"],
            postgres: &[],
        }
    }
    fn register_entity_type_validator_with_types(
        &self,
        runtime: &KhiveRuntime,
        types: &[khive_types::EntityTypeDef],
    ) {
        self.runtime("register_entity_type_validator_with_types", runtime);
        assert_eq!(types.len(), 1);
        assert_eq!(types[0].type_name, "probe-type");
    }
    async fn warm(&self) {
        self.hit("warm");
    }
    async fn apply_profile_section_feedback(
        &self,
        token: &NamespaceToken,
        profile: &str,
        signals: Value,
        attribution: Option<String>,
    ) -> Result<Value, RuntimeError> {
        self.hit("apply_profile_section_feedback");
        assert!(std::ptr::eq(token, self.token));
        assert_eq!(profile, "profile");
        assert_eq!(signals, json!({"section": 0.5}));
        assert_eq!(attribution.as_deref(), Some("target"));
        Ok(json!({"feedback": "probe"}))
    }
    fn mounted_catalog_snapshot(&self) -> Vec<MountedVerb> {
        self.hit("mounted_catalog_snapshot");
        vec![mounted()]
    }
    async fn mounted_catalog(&self) -> Result<Vec<MountedVerb>, RuntimeError> {
        self.hit("mounted_catalog");
        Err(RuntimeError::InvalidInput("probe catalog".into()))
    }
    async fn dispatch_mounted(
        &self,
        definition: &MountedVerb,
        verb: &str,
        params: Value,
        registry: &VerbRegistry,
        token: &NamespaceToken,
    ) -> Result<Value, RuntimeError> {
        self.hit("dispatch_mounted");
        self.request(verb, &params, registry, token);
        assert_eq!(definition.digest, "probe digest");
        Err(RuntimeError::InvalidInput("probe mounted dispatch".into()))
    }
    async fn dispatch(
        &self,
        verb: &str,
        params: Value,
        registry: &VerbRegistry,
        token: &NamespaceToken,
    ) -> Result<Value, RuntimeError> {
        self.hit("dispatch");
        self.request(verb, &params, registry, token);
        Ok(json!({"dispatch": "probe"}))
    }
}
const ELSEWHERE_VERB: &str = "scope.elsewhere";
const SCOPE_HANDLERS: &[khive_runtime::HandlerDef] = &[khive_runtime::HandlerDef {
    name: ELSEWHERE_VERB,
    description: "wrapped write namespace probe",
    visibility: khive_types::Visibility::Verb,
    category: khive_types::VerbCategory::Assertive,
    params: &[],
}];

/// An inner pack that writes somewhere other than the token's namespace.
struct ScopeInner;

#[async_trait::async_trait]
impl PackRuntime for ScopeInner {
    fn name(&self) -> &str {
        "scope"
    }
    fn note_kinds(&self) -> &'static [&'static str] {
        &[]
    }
    fn entity_kinds(&self) -> &'static [&'static str] {
        &[]
    }
    fn handlers(&self) -> &'static [khive_runtime::HandlerDef] {
        SCOPE_HANDLERS
    }
    fn write_namespace(&self, verb: &str, _: &Value, _: &NamespaceToken) -> Option<Namespace> {
        (verb == ELSEWHERE_VERB).then(|| Namespace::parse("scope-elsewhere").unwrap())
    }
    async fn dispatch(
        &self,
        _: &str,
        _: Value,
        _: &VerbRegistry,
        _: &NamespaceToken,
    ) -> Result<Value, RuntimeError> {
        Ok(json!({}))
    }
}

impl khive_types::Pack for BrainPackRuntime<ScopeInner> {
    const NAME: &'static str = "scope";
    const NOTE_KINDS: &'static [&'static str] = &[];
    const ENTITY_KINDS: &'static [&'static str] = &[];
    const HANDLERS: &'static [khive_runtime::HandlerDef] = SCOPE_HANDLERS;
}

/// Records the write namespace of every Gate request.
#[derive(Debug, Default)]
struct WriteNamespaceGate(Mutex<Vec<(String, Option<String>)>>);

impl khive_runtime::Gate for WriteNamespaceGate {
    fn check(
        &self,
        req: &khive_runtime::GateRequest,
    ) -> Result<khive_runtime::GateDecision, khive_runtime::GateError> {
        self.0.lock().unwrap().push((
            req.verb.clone(),
            req.write_namespace
                .as_ref()
                .map(|ns| ns.as_str().to_owned()),
        ));
        Ok(khive_runtime::GateDecision::allow())
    }
}

#[tokio::test]
async fn a_wrapped_pack_names_its_write_namespace_to_the_gate() {
    let gate = Arc::new(WriteNamespaceGate::default());
    let mut builder = VerbRegistryBuilder::new();
    builder.with_gate(gate.clone());
    builder.register(BrainPackRuntime(Arc::new(ScopeInner)));
    let registry = builder.build().expect("registry");
    registry
        .dispatch(ELSEWHERE_VERB, json!({}))
        .await
        .expect("dispatch");
    assert_eq!(
        std::mem::take(&mut *gate.0.lock().unwrap()),
        vec![(
            ELSEWHERE_VERB.to_owned(),
            Some("scope-elsewhere".to_owned())
        )]
    );
}

fn mounted() -> MountedVerb {
    MountedVerb {
        name: "probe.verb".into(),
        description: None,
        input_schema: json!({}),
        output_schema: None,
        effect: khive_runtime::mount_config::MountEffect::Read,
        digest: "probe digest".into(),
        generation: 7,
    }
}
fn runtime() -> KhiveRuntime {
    KhiveRuntime::new(RuntimeConfig {
        credentials: vec![],
        visibility_receipts: None,
        mounts: vec![],
        db_path: None,
        code_map_root: None,
        code_maps: Vec::new(),
        code_map_protected_database_paths: Vec::new(),
        wal_ceiling_bytes: 0,
        wal_ceiling_configured_bytes: 0,
        wal_ceiling_source: Default::default(),
        wal_ceiling_env_raw: None,
        disk_guard_environment: khive_db::DiskGuardEnvironment {
            reserve: None,
            legacy_reserve: None,
            deadline: None,
        },
        disk_guard_config: None,
        volume_lock_dir: None,
        default_namespace: Namespace::local(),
        engines: None,
        embedding_model: None,
        additional_embedding_models: vec![],
        gate: Arc::new(khive_runtime::AllowAllGate),
        packs: vec![],
        blob_hydration_bytes: khive_runtime::DEFAULT_BLOB_HYDRATION_BYTES,
        backend_id: BackendId::main(),
        brain_profile: None,
        visible_namespaces: vec![],
        allowed_outbound_namespaces: vec![],
        actor_id: Some("forwarding-probe".into()),
        brain: Default::default(),
        git_write: Default::default(),
        blob: Default::default(),
        exec: Default::default(),
        telemetry: Default::default(),
        display_timezone: chrono_tz::UTC,
        events_split: None,
        web: Default::default(),
        ..RuntimeConfig::no_embeddings()
    })
    .expect("isolated in-memory runtime")
}

#[tokio::test]
async fn forwards_every_runtime_method_to_the_same_inner_instance() {
    let runtime = runtime();
    let registry = VerbRegistryBuilder::new().build().unwrap();
    let token = runtime.authorize(Namespace::local()).unwrap();
    let context_source = Arc::new(ContextProbe {
        seen: Mutex::new(vec![]),
    });
    let stored_capability: Arc<dyn khive_runtime::ContextContributor> = context_source.clone();
    let inner = Arc::new(Probe {
        calls: Mutex::new(vec![]),
        state: Arc::new(71),
        context: Some(stored_capability.clone()),
        runtime: &runtime,
        registry: &registry,
        token: &token,
    });
    let wrapper = BrainPackRuntime(Arc::clone(&inner));
    macro_rules! called {
        ($name:ident, $value:expr) => {{
            let result = $value;
            assert_eq!(
                std::mem::take(&mut *inner.calls.lock().unwrap()),
                [stringify!($name)]
            );
            result
        }};
    }
    assert_eq!(called!(name, wrapper.name()), "probe");
    let state = called!(host_state, wrapper.host_state())
        .unwrap()
        .downcast::<u32>()
        .unwrap();
    assert!(Arc::ptr_eq(&state, &inner.state));
    assert!(
        matches!(called!(validate_config, wrapper.validate_config()), Err(RuntimeError::InvalidInput(s)) if s == "probe config")
    );
    assert_eq!(called!(note_kinds, wrapper.note_kinds()), &["probe-note"]);
    assert_eq!(
        called!(entity_kinds, wrapper.entity_kinds()),
        &["probe-entity"]
    );
    assert_eq!(
        called!(brain_consumer_kinds, wrapper.brain_consumer_kinds()),
        &["probe-consumer"]
    );
    assert_eq!(
        called!(
            apply_profile_section_feedback,
            wrapper
                .apply_profile_section_feedback(
                    &token,
                    "profile",
                    json!({"section": 0.5}),
                    Some("target".into())
                )
                .await
        )
        .unwrap(),
        json!({"feedback": "probe"})
    );
    assert!(called!(handlers, wrapper.handlers()).is_empty());
    assert_eq!(
        called!(input_schema, wrapper.input_schema("probe.input")),
        Some(json!({"verb": "probe.input"}))
    );
    for (verb, subject) in [
        ("probe.subject", Some("record")),
        ("probe.alternate", Some("other_record")),
        ("probe.unclassified", None),
    ] {
        assert_eq!(
            called!(audit_subject_arg, wrapper.audit_subject_arg(verb)),
            subject
        );
    }
    assert!(called!(edge_rules, wrapper.edge_rules()).is_empty());
    assert!(called!(entity_types, wrapper.entity_types()).is_empty());
    assert_eq!(called!(requires, wrapper.requires()), &["probe-required"]);
    assert!(called!(note_kind_specs, wrapper.note_kind_specs()).is_empty());
    let policies = called!(note_property_policies, wrapper.note_property_policies());
    assert_eq!(policies, &PROBE_PROPERTY_POLICIES);
    assert!(std::ptr::eq(policies, &PROBE_PROPERTY_POLICIES[..]));
    assert!(called!(note_embedding_policies, wrapper.note_embedding_policies()).is_empty());
    assert!(called!(kind_hook, wrapper.kind_hook("probe-kind")).is_none());
    let elsewhere = called!(
        write_namespace,
        wrapper.write_namespace("probe.elsewhere", &json!({"argument": 7}), &token)
    );
    assert_eq!(
        elsewhere.as_ref().map(Namespace::as_str),
        Some("probe-elsewhere")
    );
    assert!(called!(
        write_namespace,
        wrapper.write_namespace("probe.verb", &json!({"argument": 7}), &token)
    )
    .is_none());
    assert!(called!(
        reads_default_read_set,
        wrapper.reads_default_read_set("probe.elsewhere", &json!({"argument": 7}))
    ));
    assert!(!called!(
        reads_default_read_set,
        wrapper.reads_default_read_set("probe.verb", &json!({"argument": 7}))
    ));
    let capability = called!(context_contributor, wrapper.context_contributor())
        .expect("the wrapper preserves the inner Some capability");
    assert!(Arc::ptr_eq(&capability, &stored_capability));
    assert_eq!(capability.source_pack(), "probe");
    assert!(context_source.seen.lock().unwrap().is_empty());
    let absent_inner = Arc::new(Probe {
        calls: Mutex::new(vec![]),
        state: inner.state.clone(),
        context: None,
        runtime: &runtime,
        registry: &registry,
        token: &token,
    });
    assert!(BrainPackRuntime(absent_inner.clone())
        .context_contributor()
        .is_none());
    assert_eq!(*absent_inner.calls.lock().unwrap(), ["context_contributor"]);
    assert!(context_source.seen.lock().unwrap().is_empty());
    let context_request = khive_runtime::ContextRequest {
        query: Some("owned context query".into()),
        entity_ids: vec!["opaque-first-id".into(), "second-id".into()],
        consumer_kind: "probe-consumer".into(),
        budget_hint: 1234,
        hops: 4,
        fanout: 7,
        direction: khive_storage::Direction::Both,
        relations: vec!["depends_on".into(), "relates_to".into()],
    };
    let slices = capability
        .contribute(&context_request, &token)
        .await
        .expect("the returned dynamic capability executes real contribution");
    {
        let seen = context_source.seen.lock().unwrap();
        assert_eq!(seen.len(), 1);
        let (request, namespace) = &seen[0];
        assert_eq!(namespace, token.namespace().as_str());
        assert_eq!(namespace, "local");
        assert_eq!(request.query, context_request.query);
        assert_eq!(request.entity_ids, context_request.entity_ids);
        assert_eq!(request.consumer_kind, context_request.consumer_kind);
        assert_eq!(request.budget_hint, context_request.budget_hint);
        assert_eq!((request.hops, request.fanout), (4, 7));
        assert_eq!(request.direction, khive_storage::Direction::Both);
        assert_eq!(request.relations, context_request.relations);
    }
    drop(context_request);
    assert_eq!(slices.len(), 1);
    assert_eq!(slices[0].source_pack, "probe");
    assert_eq!(slices[0].kind, "probe-note");
    assert_eq!(slices[0].id, "opaque-first-id");
    assert_eq!(slices[0].score, Some(1.75));
    assert_eq!(
        slices[0].score_semantics,
        khive_runtime::ScoreSemantics::Rerank
    );
    called!(
        accept_channel_ingest_capability,
        wrapper.accept_channel_ingest_capability(
            ChannelIngestCapability::grant_for_direct_composition()
        )
    );
    let plan = called!(schema_plan, wrapper.schema_plan());
    assert_eq!(plan.pack, "probe");
    assert_eq!(plan.statements, &["probe ddl"]);
    assert!(called!(schema_column_additions, wrapper.schema_column_additions()).is_empty());
    assert!(called!(
        schema_table_replacements,
        wrapper.schema_table_replacements()
    )
    .is_empty());
    assert!(called!(validation_rules, wrapper.validation_rules()).is_empty());
    called!(register_embedders, wrapper.register_embedders(&runtime));
    called!(
        register_entity_type_validator,
        wrapper.register_entity_type_validator(&runtime)
    );
    let types = [khive_types::EntityTypeDef {
        kind: khive_types::EntityKind::Document,
        type_name: "probe-type",
        aliases: &[],
    }];
    called!(
        register_entity_type_validator_with_types,
        wrapper.register_entity_type_validator_with_types(&runtime, &types)
    );
    called!(
        register_note_mutation_hook,
        wrapper.register_note_mutation_hook(&runtime)
    );
    called!(
        register_note_search_ann_provider,
        wrapper.register_note_search_ann_provider(&runtime)
    );
    called!(
        register_note_write_validator,
        wrapper.register_note_write_validator(&runtime)
    );
    called!(warm, wrapper.warm().await);
    assert_eq!(
        called!(
            registered_embedding_model_names,
            wrapper.registered_embedding_model_names()
        ),
        ["probe-model"]
    );
    assert_eq!(
        called!(mounted_namespace, wrapper.mounted_namespace()),
        Some("probe-mount")
    );
    assert_eq!(
        called!(mounted_catalog_snapshot, wrapper.mounted_catalog_snapshot())[0].digest,
        "probe digest"
    );
    assert!(
        matches!(called!(mounted_catalog, wrapper.mounted_catalog().await), Err(RuntimeError::InvalidInput(s)) if s == "probe catalog")
    );
    assert!(
        matches!(called!(dispatch_mounted, wrapper.dispatch_mounted(&mounted(), "probe.verb", json!({"argument": 7}), &registry, &token).await), Err(RuntimeError::InvalidInput(s)) if s == "probe mounted dispatch")
    );
    assert_eq!(
        called!(
            dispatch,
            wrapper
                .dispatch("probe.verb", json!({"argument": 7}), &registry, &token)
                .await
        )
        .unwrap(),
        json!({"dispatch": "probe"})
    );
    drop(wrapper);
    drop(inner);
    drop(absent_inner);
    drop(capability);
    drop(stored_capability);
    drop(context_source);
    drop(token);
    drop(registry);
    drop(runtime);
    assert_eq!(
        serde_json::to_value(slices).unwrap(),
        json!([{
            "source_pack": "probe", "kind": "probe-note", "id": "opaque-first-id",
            "content": {"namespace": "local", "query": "owned context query", "nested": [null, {"owned": true}]},
            "score": 1.75, "score_semantics": "rerank"
        }])
    );
}
