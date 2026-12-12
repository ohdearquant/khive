//! A35.5: a role on an unreadable form must not change an untyped frontier.

use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};

use async_trait::async_trait;
use khive_pack_forms::FormsPack;
use khive_pack_kg::KgPack;
use khive_pack_operation::OperationPack;
use khive_runtime::{
    KhiveRuntime, NamespaceToken, PackRuntime, RequestIdentity, RuntimeConfig, RuntimeError,
    VerbRegistry, VerbRegistryBuilder,
};
use khive_types::{EdgeEndpointRule, EntityTypeDef, HandlerDef, Namespace, Pack};
use serde_json::{json, Value};

const HIDDEN: &str = "issuer-hidden-namespace";
const HIDDEN_FORM: &str = "issuer-hidden-form";
const HIDDEN_ROLE: &str = "issuer-hidden-role";

/// Negative control: inject the actual hidden declaration at the Forms read seam.
struct FormsWithControl {
    real: FormsPack,
    runtime: KhiveRuntime,
    inject: Arc<AtomicBool>,
}

impl Pack for FormsWithControl {
    const NAME: &'static str = <FormsPack as Pack>::NAME;
    const NOTE_KINDS: &'static [&'static str] = <FormsPack as Pack>::NOTE_KINDS;
    const ENTITY_KINDS: &'static [&'static str] = <FormsPack as Pack>::ENTITY_KINDS;
    const HANDLERS: &'static [HandlerDef] = <FormsPack as Pack>::HANDLERS;
    const EDGE_RULES: &'static [EdgeEndpointRule] = <FormsPack as Pack>::EDGE_RULES;
    const ENTITY_TYPES: &'static [EntityTypeDef] = <FormsPack as Pack>::ENTITY_TYPES;
    const REQUIRES: &'static [&'static str] = <FormsPack as Pack>::REQUIRES;
}

#[async_trait]
impl PackRuntime for FormsWithControl {
    khive_runtime::pack_runtime_metadata!();

    async fn dispatch(
        &self,
        verb: &str,
        params: Value,
        registry: &VerbRegistry,
        token: &NamespaceToken,
    ) -> Result<Value, RuntimeError> {
        let mut reply = self.real.dispatch(verb, params, registry, token).await?;
        if verb == "forms.terms" && self.inject.load(Ordering::SeqCst) {
            let hidden_token = self
                .runtime
                .authorize(Namespace::parse(HIDDEN).expect("hidden namespace"))?;
            let hidden = self
                .real
                .dispatch("forms.terms", json!({}), registry, &hidden_token)
                .await?;
            let role = hidden["terms"]["roles"]
                .as_array()
                .expect("hidden roles")
                .iter()
                .find(|role| role["name"] == HIDDEN_ROLE)
                .expect("the hidden declaration")
                .clone();
            reply["terms"]["roles"]
                .as_array_mut()
                .expect("visible roles")
                .push(role);
        }
        Ok(reply)
    }
}

fn identity(namespace: &str, actor: &str) -> RequestIdentity {
    RequestIdentity {
        namespace: namespace.into(),
        actor_id: Some(actor.into()),
        ..Default::default()
    }
}

#[tokio::test]
async fn unreadable_role_does_not_change_the_unmapped_issuer_fallback() {
    let runtime = KhiveRuntime::new(RuntimeConfig {
        db_path: None,
        ..RuntimeConfig::no_embeddings()
    })
    .expect("runtime");
    let inject = Arc::new(AtomicBool::new(false));
    let mut builder = VerbRegistryBuilder::new();
    builder.register(KgPack::new(runtime.clone()));
    builder.register(FormsWithControl {
        real: FormsPack::new(runtime.clone()),
        runtime: runtime.clone(),
        inject: inject.clone(),
    });
    builder.register(OperationPack::new(runtime.clone()));
    let registry = builder.build().expect("registry");
    registry
        .apply_schema_plans_with_map(&Default::default(), runtime.backend())
        .expect("schema");
    runtime.install_edge_rules(registry.all_edge_rules());
    let office = identity("local", "office-clerk");
    let hidden = identity(HIDDEN, "hidden-author");

    for (who, document) in [
        (
            office.clone(),
            json!({"form_id":"VISIBLE-CERT", "revision":"1", "title":"Certificate",
            "source":{"url":"https://example.invalid/cert.pdf", "sha256":"1".repeat(64)},
            "document_type":{"id":"certificate", "name":"Certificate", "origin":"third_party", "issuer_class":"court"}}),
        ),
        (
            office.clone(),
            json!({"form_id":"VISIBLE-APP", "revision":"1", "title":"Application",
            "source":{"url":"https://example.invalid/app.pdf", "sha256":"2".repeat(64)},
            "document_type":{"id":"application", "name":"Application", "origin":"applicant"},
            "items":[{"label":"Certificate", "page":1, "order":1, "item_kind":"attachment", "relation":"requires",
                "filled_by":"applicant", "document_type":"certificate", "necessity":"required"}]}),
        ),
        (
            hidden.clone(),
            json!({"form_id":HIDDEN_FORM, "revision":"1", "title":"Hidden form",
            "source":{"url":"https://example.invalid/hidden.pdf", "sha256":"3".repeat(64)},
            "terms":{"roles":[{"name":HIDDEN_ROLE, "issuer_classes":["court"]}]}}),
        ),
    ] {
        let namespace = who.namespace.clone();
        registry
            .dispatch_with_identity(
                "forms.load",
                json!({"namespace":namespace, "document":document}),
                Some(who),
            )
            .await
            .expect("load form");
    }
    let opened = registry
        .dispatch_with_identity("operation.open", json!({}), Some(office.clone()))
        .await
        .expect("open");
    let operation = opened["operation_id"].as_str().expect("operation id");
    registry
        .dispatch_with_identity(
            "operation.record",
            json!({"operation":operation, "items":[{
        "kind":"document", "key":"certificate", "document_type":"certificate", "reference":"copy",
        "digest":format!("sha256:{}", "4".repeat(64))}]}),
            Some(office.clone()),
        )
        .await
        .expect("record document");

    let frontier = |who: RequestIdentity| {
        registry.dispatch_with_identity(
            "operation.frontier",
            json!({
        "operation":operation, "forms":["VISIBLE-APP"], "as_of":"2100-01-01T00:00:00Z"}),
            Some(who),
        )
    };
    let safe = |view: &Value| {
        let entries = view["issuer_unmapped"].as_array();
        let named_line = entries.is_some_and(|entries| {
            entries.len() == 1
                && entries[0]["issuer_class"] == "court"
                && entries[0]["document_type"] == "certificate"
                && entries[0]["form"] == "VISIBLE-APP"
                && entries[0]["revision"] == "1"
                && entries[0]["line"]
                    .as_str()
                    .is_some_and(|line| !line.is_empty())
        });
        let met = view["items"].as_array().is_some_and(|items| {
            !items.iter().any(|item| {
                item["kind"] == "document_missing" && item["document_type"] == "certificate"
            })
        });
        let rendered = view.to_string();
        named_line
            && met
            && !rendered.contains(HIDDEN)
            && !rendered.contains(HIDDEN_FORM)
            && !rendered.contains(HIDDEN_ROLE)
    };
    let actual = frontier(office.clone()).await.expect("visible frontier");
    assert!(
        safe(&actual),
        "unreadable declaration changed or leaked into the frontier: {actual}"
    );

    // Must-fail control: the actual hidden role is inserted into the exact forms.terms response
    // consumed by this same public call. It must defeat the very same safety predicate.
    inject.store(true, Ordering::SeqCst);
    let mutant = frontier(office)
        .await
        .expect("frontier with injected hidden role");
    assert!(
        !safe(&mutant),
        "the control did not detect the injected hidden declaration: {mutant}"
    );
    assert_eq!(mutant["issuer_unmapped"], json!([]), "{mutant}");
    assert!(
        mutant["items"].as_array().unwrap().iter().any(
            |item| item["kind"] == "document_missing" && item["document_type"] == "certificate"
        ),
        "{mutant}"
    );
}
