//! exec.run waits for its tool policy decision at most `[exec]
//! policy_timeout_s` (ADR-181 Amendment 22). The decision waits here on the
//! store's writer, held from just before the run. One test holds the writer at
//! a time, so no other test in this binary waits on it.

use std::time::Duration;

use khive_pack_blob::BlobPack;
use khive_pack_exec::ExecPack;
use khive_pack_kg::KgPack;
use khive_pack_tool::ToolPack;
use khive_runtime::engine_config::ExecSectionConfig;
use khive_runtime::{
    KhiveRuntime, RequestIdentity, RuntimeConfig, VerbRegistry, VerbRegistryBuilder,
};
use serde_json::{json, Value};

const OWNER: &str = "owner:ops";
const AGENT: &str = "agent:runner";
const TOOL: &str = "sh";

struct Fixture {
    runtime: KhiveRuntime,
    registry: VerbRegistry,
    root: std::path::PathBuf,
    _dir: tempfile::TempDir,
}

fn identity(actor: &str) -> RequestIdentity {
    RequestIdentity {
        namespace: "local".into(),
        actor_id: Some(actor.into()),
        ..Default::default()
    }
}

/// A store file with `policy_timeout_s` at one second, and the shell granted
/// to the agent.
async fn fixture() -> Fixture {
    let dir = tempfile::tempdir().expect("tempdir");
    let base = dir.path().canonicalize().expect("canonical tempdir");
    let root = base.join("exec-root");
    let runtime = KhiveRuntime::new(RuntimeConfig {
        db_path: Some(base.join("khive.db")),
        exec: ExecSectionConfig {
            root: Some(root.to_string_lossy().to_string()),
            policy_timeout_s: Some(1),
            ..Default::default()
        },
        ..RuntimeConfig::no_embeddings()
    })
    .expect("file runtime");
    let mut builder = VerbRegistryBuilder::new();
    builder.register(KgPack::new(runtime.clone()));
    builder.register(BlobPack::new(runtime.clone()));
    builder.register(ToolPack::new(runtime.clone()));
    builder.register(ExecPack::new(runtime.clone()));
    let registry = builder.build().expect("registry builds");
    registry.apply_schema_plans(runtime.backend());
    runtime.install_edge_rules(registry.all_edge_rules());
    let fixture = Fixture {
        runtime,
        registry,
        root,
        _dir: dir,
    };
    fixture
        .ok_as(
            OWNER,
            "tool.register",
            json!({
                "name": TOOL, "kind": "tool", "description": "shell",
                "source": "exec:/bin/sh", "side_effect": "write", "trust": "first_party",
            }),
        )
        .await;
    let request = fixture
        .ok_as(
            AGENT,
            "tool.request",
            json!({ "tool": TOOL, "actor": AGENT }),
        )
        .await;
    fixture
        .ok_as(OWNER, "tool.grant", json!({ "id": request["request_id"] }))
        .await;
    fixture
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

    /// The agent's run while the store's writer is held for `hold`, from just
    /// before the call: its refusal and its receipt.
    async fn run_with_writer_held(&self, hold: Duration) -> (String, Value) {
        let sql = self.runtime.sql();
        let (held, holding) = tokio::sync::oneshot::channel();
        let handle = tokio::runtime::Handle::current();
        let holder = tokio::task::spawn_blocking(move || {
            handle.block_on(sql.atomic_unit(Box::new(move |_writer| {
                Box::pin(async move {
                    let _ = held.send(());
                    std::thread::sleep(hold);
                    Ok(Box::new(()) as Box<dyn std::any::Any + Send>)
                })
            })))
        });
        if holding.await.is_err() {
            panic!("the writer was not held: {:?}", holder.await);
        }
        let error = self
            .call_as(
                AGENT,
                "exec.run",
                json!({ "tool": TOOL, "actor": AGENT, "tree": "intentionally-invalid-tree" }),
            )
            .await
            .unwrap_err();
        holder.await.unwrap().expect("the hold commits");
        let id = error
            .rsplit_once("receipt_id=")
            .and_then(|(_, rest)| rest.strip_suffix(')'))
            .unwrap_or_else(|| panic!("no receipt id in {error}"))
            .to_string();
        let receipt = self.ok_as(AGENT, "exec.receipt", json!({ "id": id })).await;
        (error, receipt)
    }
}

/// Both arms run in one test, one after the other, so one hold is in place at
/// a time. Each hold stays under the store's two-second wait for a write slot,
/// so the refusal's receipt is written once the hold ends.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_policy_decision_is_bounded() {
    let f = fixture().await;

    // Inside the bound: the decision lands after half a second, and the run
    // goes on to its tree refusal.
    let (error, receipt) = f.run_with_writer_held(Duration::from_millis(500)).await;
    assert!(error.contains("tree:"), "{error}");
    assert_eq!(receipt["decision"]["source"], "grant", "{receipt}");
    assert!(receipt.get("refusal").is_none(), "{receipt}");

    // Past the bound: a hold of a second and a half against one second.
    let (error, receipt) = f.run_with_writer_held(Duration::from_millis(1500)).await;
    assert!(
        error.contains("policy evaluation did not finish within policy_timeout_s (1 s)"),
        "{error}"
    );
    assert!(!error.contains("tree:"), "the run read its tree: {error}");
    assert_eq!(receipt["denied"], true, "{receipt}");
    assert_eq!(receipt["refusal"]["code"], "policy_time_limit", "{receipt}");
    assert_eq!(receipt["refusal"]["detail"]["time_cap_ms"], 1000);
    let elapsed = receipt["refusal"]["detail"]["elapsed_ms"].as_u64().unwrap();
    assert!((1000..1500).contains(&elapsed), "elapsed {elapsed} ms");
    assert!(receipt["decision"].is_null(), "{receipt}");
    assert!(!f.root.exists(), "a refused run materialized");
}
