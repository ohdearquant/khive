//! exec.run spends one use of a counted grant once its pre-launch checks pass
//! (ADR-180 Amendment 9 item 7).

use khive_pack_blob::BlobPack;
use khive_pack_exec::ExecPack;
use khive_pack_kg::KgPack;
use khive_pack_tool::ToolPack;
use khive_runtime::engine_config::ExecSectionConfig;
use khive_runtime::{
    KhiveRuntime, RequestIdentity, RuntimeConfig, VerbRegistry, VerbRegistryBuilder,
};
use khive_storage::BlobStore;
use serde_json::{json, Value};
use std::sync::Arc;

const OWNER: &str = "owner:ops";
const AGENT: &str = "agent:runner";
const TOOL: &str = "sh";

struct Fixture {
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
        registry,
        _dir: dir,
    }
}

impl Fixture {
    async fn call_as(
        &self,
        actor: Option<&str>,
        verb: &str,
        params: Value,
    ) -> Result<Value, String> {
        self.registry
            .dispatch_with_identity(verb, params, actor.map(identity))
            .await
            .map_err(|error| error.to_string())
    }

    async fn ok_as(&self, actor: Option<&str>, verb: &str, params: Value) -> Value {
        self.call_as(actor, verb, params)
            .await
            .unwrap_or_else(|error| panic!("{verb} failed: {error}"))
    }

    /// Register the shell, have the agent ask for it and the owner grant it
    /// for one run.
    async fn counted_grant(&self) -> String {
        self.ok_as(
            Some(OWNER),
            "tool.register",
            json!({
                "name": TOOL, "kind": "tool", "description": "shell",
                "source": "exec:/bin/sh", "side_effect": "write", "trust": "first_party",
            }),
        )
        .await;
        let request = self
            .ok_as(
                Some(AGENT),
                "tool.request",
                json!({ "tool": TOOL, "actor": AGENT }),
            )
            .await;
        let granted = self
            .ok_as(
                Some(OWNER),
                "tool.grant",
                json!({ "id": request["request_id"], "uses": 1 }),
            )
            .await;
        assert_eq!(granted["grant"]["uses_left"], 1, "{granted}");
        granted["grant"]["id"].as_str().unwrap().to_string()
    }

    async fn check(&self) -> Value {
        self.ok_as(
            Some(AGENT),
            "tool.check",
            json!({ "tool": TOOL, "actor": AGENT }),
        )
        .await
    }

    #[cfg(target_os = "macos")]
    async fn tree(&self) -> String {
        use base64::Engine;
        let encoded = base64::engine::general_purpose::STANDARD.encode(b"in");
        let put = self
            .ok_as(None, "blob.put", json!({ "bytes": encoded }))
            .await;
        let content_ref = put
            .get("ref")
            .or_else(|| put.get("content_ref"))
            .and_then(Value::as_str)
            .unwrap_or_else(|| panic!("blob.put result has no ref: {put}"))
            .to_string();
        let tree = self
            .ok_as(
                None,
                "exec.tree",
                json!({ "entries": [{ "path": "input", "ref": content_ref, "mode": 644 }] }),
            )
            .await;
        tree["tree"].as_str().expect("tree ref").to_string()
    }
}

/// A run that writes a marker file, so a receipt shows that its child ran.
#[cfg(target_os = "macos")]
fn marked_run(tree: &str) -> Value {
    json!({
        "tree": tree, "tool": TOOL, "args": ["-c", "printf ran > marker"],
        "actor": AGENT, "declared_write_paths": ["marker"],
    })
}

/// Whether a receipt is of a child that ran to a clean exit and wrote its
/// marker. A receipt alone is not that: a run that fails to hydrate its tree
/// or to spawn after the spend also returns one, with `success: false`.
#[cfg(target_os = "macos")]
fn child_ran(receipt: &Value) -> bool {
    receipt["success"] == true
        && receipt["exit_code"] == 0
        && receipt["changed"]
            .as_array()
            .is_some_and(|changed| changed.iter().any(|change| change["path"] == "marker"))
}

#[tokio::test]
async fn a_run_refused_before_launch_spends_no_use() {
    let f = fixture();
    let id = f.counted_grant().await;
    let error = f
        .call_as(
            Some(AGENT),
            "exec.run",
            json!({ "tree": "intentionally-invalid-tree", "tool": TOOL, "actor": AGENT }),
        )
        .await
        .expect_err("the tree is invalid");
    assert!(error.contains("tree:"), "{error}");
    let checked = f.check().await;
    assert_eq!(checked["grant_id"], id, "{checked}");
    assert_eq!(checked["uses_left"], 1, "{checked}");
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn a_grant_of_one_use_runs_once_and_the_second_run_is_decided_without_it() {
    let f = fixture();
    let id = f.counted_grant().await;
    let tree = f.tree().await;
    let run = marked_run(&tree);

    // The first run's child runs and writes its marker.
    let first = f.ok_as(Some(AGENT), "exec.run", run.clone()).await;
    let receipt = &first["receipt"];
    assert_eq!(receipt["denied"], false, "{receipt}");
    assert!(child_ran(receipt), "{receipt}");
    assert_eq!(receipt["decision"]["source"], "grant", "{receipt}");
    assert_eq!(receipt["decision"]["id"], id, "{receipt}");
    assert_eq!(receipt["decision"]["uses_left"], 0, "{receipt}");

    let checked = f.check().await;
    assert_eq!(checked["source"], "default", "{checked}");
    let error = f
        .call_as(Some(AGENT), "exec.run", run)
        .await
        .expect_err("the spent grant no longer allows");
    assert!(error.contains("= ask from default"), "{error}");
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn of_two_concurrent_runs_on_one_use_exactly_one_runs() {
    let f = fixture();
    f.counted_grant().await;
    let tree = f.tree().await;
    let run = marked_run(&tree);
    let (first, second) = tokio::join!(
        f.call_as(Some(AGENT), "exec.run", run.clone()),
        f.call_as(Some(AGENT), "exec.run", run.clone()),
    );
    let results = [first, second];
    let dispatched = results.iter().filter(|result| result.is_ok()).count();
    assert_eq!(dispatched, 1, "{results:?}");
    // Exactly one child ran: the one returned receipt is of a child that
    // wrote its marker, and the other run returned no receipt.
    let ran = results
        .iter()
        .filter_map(|result| result.as_ref().ok())
        .filter(|out| child_ran(&out["receipt"]))
        .count();
    assert_eq!(ran, 1, "{results:?}");
    let refused = results
        .iter()
        .find_map(|result| result.as_ref().err())
        .expect("one run is refused");
    // The loser either decided before the use was spent and is refused at the
    // spend, or decided after it and is refused by the default.
    assert!(
        refused.contains("no longer allows") || refused.contains("= ask from default"),
        "{refused}"
    );
}
