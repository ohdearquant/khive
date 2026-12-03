//! A decision on a registered tool uses the stricter of the row's side effect
//! and its target's own class (ADR-180 Amendment 9 item 3).

use khive_pack_kg::KgPack;
use khive_pack_tool::ToolPack;
use khive_runtime::mount_config::{MountConfig, MountEffect, MountToolConfig};
use khive_runtime::{KhiveRuntime, RuntimeConfig, VerbRegistry, VerbRegistryBuilder};
use serde_json::{json, Value};

const ACTOR: &str = "agent:caller";

fn mount(name: &str, tools: &[(&str, MountEffect)]) -> MountConfig {
    MountConfig {
        name: name.into(),
        transport: "stdio".into(),
        command: "/absolute/path/to/server".into(),
        args: Vec::new(),
        env: Vec::new(),
        credential: None,
        tools: tools
            .iter()
            .map(|(name, effect)| MountToolConfig {
                name: (*name).into(),
                effect: *effect,
            })
            .collect(),
        timeout_ms: 1_000,
    }
}

struct Fixture {
    registry: VerbRegistry,
}

impl Fixture {
    fn new(mounts: Vec<MountConfig>) -> Self {
        let rt = KhiveRuntime::new(RuntimeConfig {
            db_path: None,
            packs: vec!["kg".into()],
            brain_profile: None,
            actor_id: None,
            mounts,
            ..RuntimeConfig::no_embeddings()
        })
        .expect("memory runtime");
        let mut builder = VerbRegistryBuilder::new();
        builder.with_actor_id(Some("agent:approver".into()));
        builder.register(KgPack::new(rt.clone()));
        builder.register(ToolPack::new(rt.clone()));
        let registry = builder.build().unwrap();
        registry.apply_schema_plans(rt.backend());
        rt.install_edge_rules(registry.all_edge_rules());
        Self { registry }
    }

    async fn call(&self, verb: &str, args: Value) -> Value {
        self.registry
            .dispatch(verb, args)
            .await
            .unwrap_or_else(|error| panic!("{verb}: {error}"))
    }

    async fn register(&self, name: &str, source: &str, side_effect: &str) {
        self.call(
            "tool.register",
            json!({
                "name": name,
                "source": source,
                "side_effect": side_effect,
                "description": format!("quartzrecord {name}"),
            }),
        )
        .await;
    }

    /// Every surface that reports a decision for a registered row agrees:
    /// `tool.check`, `tool.describe`, `tool.list` with decisions and
    /// `tool.suggest`. The row itself keeps the side effect its registrant wrote.
    async fn assert_decided(&self, cases: &[(&str, &str, &str, &str)]) {
        let listed = self
            .call(
                "tool.list",
                json!({"include_decision": true, "actor": ACTOR, "limit": 100}),
            )
            .await;
        let suggested = self
            .call(
                "tool.suggest",
                json!({"query": "quartzrecord", "actor": ACTOR, "limit": 50}),
            )
            .await;
        for (name, row_side_effect, decision, side_effect) in cases {
            let checked = self
                .call("tool.check", json!({"tool": name, "actor": ACTOR}))
                .await;
            assert_eq!(checked["decision"], *decision, "{name}: {checked}");
            assert_eq!(checked["source"], "default", "{name}: {checked}");
            assert_eq!(checked["side_effect"], *side_effect, "{name}: {checked}");

            let described = self
                .call("tool.describe", json!({"tool": name, "actor": ACTOR}))
                .await["tool"]
                .clone();
            assert_eq!(described["side_effect"], *row_side_effect, "{name}");
            assert_eq!(described["decision"]["decision"], *decision, "{name}");
            assert_eq!(described["decision"]["side_effect"], *side_effect, "{name}");

            let row = listed["tools"]
                .as_array()
                .unwrap()
                .iter()
                .find(|row| row["name"] == *name)
                .unwrap_or_else(|| panic!("{name} listed: {listed}"));
            assert_eq!(row["side_effect"], *row_side_effect, "{name}");
            assert_eq!(row["decision"]["decision"], *decision, "{name}: {row}");

            let hit = suggested["results"]
                .as_array()
                .unwrap()
                .iter()
                .find(|row| row["name"] == *name)
                .unwrap_or_else(|| panic!("{name} suggested: {suggested}"));
            assert_eq!(hit["decision"]["decision"], *decision, "{name}: {hit}");
        }
    }
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn a_khive_row_that_claims_read_for_a_mutating_verb_is_decided_as_write() {
    let f = Fixture::new(Vec::new());
    f.register("delete", "khive:kg", "read").await;
    f.register("unclassified_probe", "khive:kg", "read").await;
    f.register("stats", "khive:kg", "read").await;
    f.register("get", "khive:kg", "irreversible").await;
    f.register("create", "khive:kg", "egress").await;
    f.assert_decided(&[
        // The gate classifies `delete` as a write, and a verb it does not
        // classify counts as one.
        ("delete", "read", "ask", "write"),
        ("unclassified_probe", "read", "ask", "write"),
        // Control: the gate classifies `stats` as a read.
        ("stats", "read", "allow", "read"),
        // A row stricter than its target keeps its own value.
        ("get", "irreversible", "ask", "irreversible"),
        ("create", "egress", "ask", "egress"),
    ])
    .await;
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn an_mcp_row_is_read_only_when_its_mount_lists_the_tool_as_read() {
    let f = Fixture::new(vec![mount(
        "demo",
        &[("echo", MountEffect::Read), ("send", MountEffect::Mutating)],
    )]);
    f.register("echo", "mcp:demo", "read").await;
    f.register("demo.echo", "mcp:demo", "read").await;
    f.register("send", "mcp:demo", "read").await;
    f.register("absent", "mcp:demo", "read").await;
    f.register("lookup", "mcp:nomount", "read").await;
    f.register("other.echo", "mcp:demo", "read").await;
    f.assert_decided(&[
        ("echo", "read", "allow", "read"),
        // A name that already begins with the server names the same tool.
        ("demo.echo", "read", "allow", "read"),
        ("send", "read", "ask", "write"),
        ("absent", "read", "ask", "write"),
        ("lookup", "read", "ask", "write"),
        // Another server's prefix is not stripped.
        ("other.echo", "read", "ask", "write"),
    ])
    .await;
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn a_khive_row_naming_another_packs_verb_is_decided_as_write() {
    let f = Fixture::new(Vec::new());
    // Both verbs are reads at the gate, but neither is the named pack's.
    f.register("memory.recall", "khive:kg", "read").await;
    f.register("stats", "khive:memory", "read").await;
    f.assert_decided(&[
        ("memory.recall", "read", "ask", "write"),
        ("stats", "read", "ask", "write"),
    ])
    .await;
}

#[test]
fn a_khive_row_reads_only_for_a_verb_its_own_pack_serves() {
    use khive_pack_tool::policy::effective_side_effect;
    let decided =
        |source: &str, name: &str| effective_side_effect(&[], Some(source), name, Some("read"));
    assert_eq!(
        decided("khive:kg", "memory.recall").as_deref(),
        Some("write")
    );
    assert_eq!(decided("khive:memory", "stats").as_deref(), Some("write"));
    // Controls: each verb under the pack that serves it.
    assert_eq!(
        decided("khive:memory", "memory.recall").as_deref(),
        Some("read")
    );
    assert_eq!(decided("khive:kg", "stats").as_deref(), Some("read"));
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn other_sources_keep_the_rows_side_effect() {
    let f = Fixture::new(Vec::new());
    f.register("notes", "skills:local", "read").await;
    f.register("unsourced", "plugin", "read").await;
    f.assert_decided(&[
        ("notes", "read", "allow", "read"),
        ("unsourced", "read", "allow", "read"),
    ])
    .await;
}
