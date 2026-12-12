//! A refusal reaches the caller as an invalid input carrying its code, whether it is found
//! before the write or inside the unit that writes: the wire error has kind `invalid_input`
//! and `code` naming the refusal, never a storage failure with the code only in its text.

use khive_pack_operation::OperationPack;
use khive_runtime::{
    runtime_error_value, DomainDisposition, KhiveRuntime, PackRegistry, RequestIdentity,
    RuntimeConfig, RuntimeError, VerbRegistry, VerbRegistryBuilder,
};
use khive_types::{ErrorKind, Pack};
use serde_json::{json, Value};

use khive_pack_forms as _;
use khive_pack_kg as _;

const OFFICE: &str = "office-1";

fn office() -> RequestIdentity {
    RequestIdentity {
        namespace: "local".to_owned(),
        actor_id: Some(OFFICE.to_owned()),
        ..Default::default()
    }
}

struct Store {
    registry: VerbRegistry,
    _runtime: KhiveRuntime,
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
            actor_id: Some(OFFICE.to_owned()),
            ..RuntimeConfig::no_embeddings()
        })
        .expect("in-memory runtime without embedding services");
        let mut builder = VerbRegistryBuilder::new();
        builder.with_actor_id(Some(OFFICE.to_owned()));
        PackRegistry::register_packs(&packs, runtime.clone(), &mut builder)
            .expect("the operation pack and the packs it requires are discovered");
        let registry = builder.build().expect("registry");
        registry
            .apply_schema_plans_with_map(&Default::default(), runtime.backend())
            .expect("pack schema installation");
        runtime.install_edge_rules(registry.all_edge_rules());
        Self {
            registry,
            _runtime: runtime,
        }
    }

    async fn call(&self, verb: &str, params: Value) -> Value {
        self.registry
            .dispatch_with_identity(verb, params.clone(), Some(office()))
            .await
            .unwrap_or_else(|error| panic!("{verb} {params}: {error}"))
    }

    async fn refused(&self, verb: &str, params: Value) -> RuntimeError {
        match self
            .registry
            .dispatch_with_identity(verb, params.clone(), Some(office()))
            .await
        {
            Ok(reply) => panic!("{verb} {params} was accepted: {reply}"),
            Err(error) => error,
        }
    }
}

/// The refusal as the pack raises it and as the wire gives it.
fn assert_refusal(error: RuntimeError, verb: &str, code: &str) {
    let RuntimeError::Khive(raised) = error.refusal_source() else {
        panic!("{verb}: {code} is raised as a structured invalid input, got {error:?}");
    };
    assert_eq!(raised.kind(), ErrorKind::InvalidInput, "{error}");
    assert_eq!(
        raised.details().and_then(|details| details.get("refusal")),
        Some(code),
        "{error}"
    );
    let wire = runtime_error_value(error, DomainDisposition::Unknown);
    assert_eq!(wire["kind"], "invalid_input", "{wire}");
    assert_eq!(wire["code"], code, "{wire}");
    assert_eq!(wire["details"]["refusal"], code, "{wire}");
    assert!(wire.get("stage").is_none(), "{wire}");
    let prefix = format!("invalid input: {verb}: {code}: ");
    assert!(
        wire["message"]
            .as_str()
            .is_some_and(|message| message.starts_with(&prefix)),
        "the message keeps its text, {prefix:?}: {wire}"
    );
}

#[tokio::test]
async fn a_refusal_before_the_write_carries_its_code() {
    let store = Store::new();
    let error = store
        .refused(
            "operation.import_records",
            json!({"document": {"format": "not-a-records-format", "operations": []}}),
        )
        .await;
    assert_refusal(error, "operation.import_records", "invalid_document");
}

#[tokio::test]
async fn a_refusal_inside_the_write_carries_its_code_and_is_no_storage_failure() {
    let store = Store::new();
    let opened = store.call("operation.open", json!({})).await;
    let id = opened["operation_id"]
        .as_str()
        .expect("open returns the operation id")
        .to_owned();
    let document = store
        .call("operation.export_records", json!({"ids": [id]}))
        .await;
    // The operation is held in the namespace the import writes, which the unit finds
    // before its first insert and refuses, rolling the unit back.
    let error = store
        .refused("operation.import_records", json!({"document": document}))
        .await;
    assert_refusal(error, "operation.import_records", "operation_present");

    let listed = store.call("operation.list", json!({})).await;
    assert_eq!(
        listed["headers"].as_array().map(Vec::len),
        Some(1),
        "the refused import wrote nothing: {listed}"
    );
}

#[tokio::test]
async fn a_parameter_error_that_names_no_refusal_is_unchanged() {
    let store = Store::new();
    let error = store.refused("operation.import_records", json!({})).await;
    assert!(
        matches!(error.refusal_source(), RuntimeError::InvalidInput(_)),
        "a missing parameter is a plain invalid input: {error:?}"
    );
    let wire = runtime_error_value(error, DomainDisposition::Unknown);
    assert_eq!(wire["kind"], "runtime_error", "{wire}");
    assert!(wire.get("code").is_none(), "{wire}");
}
