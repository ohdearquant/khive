//! exec.run does not answer from a grant bound to one call's arguments
//! (ADR-180 Amendment 14 item 3).

use khive_pack_blob::BlobPack;
use khive_pack_exec::ExecPack;
use khive_pack_kg::KgPack;
use khive_pack_tool::ToolPack;
use khive_runtime::engine_config::ExecSectionConfig;
use khive_runtime::{
    KhiveRuntime, RequestIdentity, RuntimeConfig, VerbRegistry, VerbRegistryBuilder,
};
use khive_storage::{BlobStore, SqlStatement, SqlValue};
use serde_json::{json, Value};
use std::sync::Arc;

const OWNER: &str = "owner:ops";
const AGENT: &str = "agent:runner";
const TOOL: &str = "sh";

struct Fixture {
    rt: KhiveRuntime,
    registry: VerbRegistry,
    _dir: tempfile::TempDir,
}

fn identity(actor: &str) -> RequestIdentity {
    RequestIdentity {
        namespace: "local".into(),
        actor_id: Some(actor.into()),
        ..Default::default()
    }
}

fn fixture() -> Fixture {
    let dir = tempfile::tempdir().expect("tempdir");
    let base = dir.path().canonicalize().expect("canonical tempdir");
    let cfg = RuntimeConfig {
        db_path: Some(base.join("khive.db")),
        exec: ExecSectionConfig {
            root: Some(base.join("exec-root").to_string_lossy().to_string()),
            read_roots: vec!["/bin".into(), "/usr/bin".into()],
            timeout_default_s: Some(5.0),
            timeout_max_s: Some(10.0),
            ..Default::default()
        },
        ..RuntimeConfig::no_embeddings()
    };
    let rt = KhiveRuntime::new(cfg).expect("file runtime");
    let blobs =
        khive_db::stores::blob::FsBlobStore::new(base.join("blobs"), 0).expect("fs blob store");
    let store: Arc<dyn BlobStore> = Arc::new(blobs);
    rt.install_blob_store(store).expect("install blob store");
    let mut builder = VerbRegistryBuilder::new();
    builder.register(KgPack::new(rt.clone()));
    builder.register(BlobPack::new(rt.clone()));
    builder.register(ToolPack::new(rt.clone()));
    builder.register(ExecPack::new(rt.clone()));
    let registry = builder.build().expect("registry builds");
    registry.apply_schema_plans(rt.backend());
    rt.install_edge_rules(registry.all_edge_rules());
    Fixture {
        rt,
        registry,
        _dir: dir,
    }
}

impl Fixture {
    async fn call_as(&self, actor: &str, verb: &str, params: Value) -> Result<Value, String> {
        self.registry
            .dispatch_with_identity(verb, params, Some(identity(actor)))
            .await
            .map_err(|error| error.to_string())
    }

    async fn ok_as(&self, actor: &str, verb: &str, params: Value) -> Value {
        self.call_as(actor, verb, params)
            .await
            .unwrap_or_else(|error| panic!("{verb} failed: {error}"))
    }

    /// Set the grant's stored digest. An exec: row cannot hold a request's
    /// args, so the binding is written to the row itself.
    async fn bind(&self, grant: &str, digest: Option<String>) {
        self.rt
            .sql()
            .writer()
            .await
            .expect("writer")
            .execute(SqlStatement {
                sql: "UPDATE tool_grants SET args_digest = ?1 WHERE id = ?2".into(),
                params: vec![
                    digest.map_or(SqlValue::Null, SqlValue::Text),
                    SqlValue::Text(grant.into()),
                ],
                label: None,
            })
            .await
            .expect("bind the grant");
    }
}

#[tokio::test]
async fn exec_run_is_not_admitted_by_a_grant_bound_to_one_calls_arguments() {
    let f = fixture();
    f.ok_as(
        OWNER,
        "tool.register",
        json!({
            "name": TOOL, "kind": "tool", "description": "shell",
            "source": "exec:/bin/sh", "side_effect": "write", "trust": "first_party",
        }),
    )
    .await;
    let request = f
        .ok_as(
            AGENT,
            "tool.request",
            json!({ "tool": TOOL, "actor": AGENT }),
        )
        .await;
    let grant = request["request_id"]
        .as_str()
        .expect("request id")
        .to_string();
    f.ok_as(OWNER, "tool.grant", json!({ "id": grant })).await;
    let run = json!({ "tree": "intentionally-invalid-tree", "tool": TOOL, "actor": AGENT });

    let empty = khive_pack_tool::policy::args_digest(&json!({})).expect("digest");
    f.bind(&grant, Some(empty)).await;
    let error = f
        .call_as(AGENT, "exec.run", run.clone())
        .await
        .expect_err("the bound grant does not admit");
    assert!(error.contains("= ask from default"), "{error}");
    assert!(!error.contains("tree:"), "{error}");
    let checked = f
        .ok_as(AGENT, "tool.check", json!({ "tool": TOOL, "actor": AGENT }))
        .await;
    assert_eq!(checked["source"], "default", "{checked}");

    // Control: the same grant unbound admits the run, which then reaches
    // the tree check.
    f.bind(&grant, None).await;
    let error = f
        .call_as(AGENT, "exec.run", run)
        .await
        .expect_err("the tree is invalid");
    assert!(error.contains("tree:"), "{error}");
}
