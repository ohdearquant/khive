use khive_pack_kg::KgPack;
use khive_runtime::{KhiveRuntime, VerbRegistry, VerbRegistryBuilder};
use serde_json::{json, Value};

use crate::vocab::TOOL_HANDLERS;

fn registry() -> VerbRegistry {
    let rt = KhiveRuntime::memory().unwrap();
    let mut builder = VerbRegistryBuilder::new();
    builder.register(KgPack::new(rt.clone()));
    builder.register(crate::ToolPack::new(rt.clone()));
    let registry = builder.build().unwrap();
    registry.apply_schema_plans(rt.backend());
    rt.install_edge_rules(registry.all_edge_rules());
    registry
}

async fn listed(registry: &VerbRegistry) -> usize {
    registry.dispatch("tool.list", json!({})).await.unwrap()["tools"]
        .as_array()
        .unwrap()
        .len()
}

/// `trust_origin` is not an argument of tool.register: it is refused by name,
/// the refusal lists the accepted arguments (`trust` among them), and nothing
/// is written. The same call spelled with `trust` registers the row.
#[tokio::test]
async fn register_refuses_an_undeclared_argument_and_writes_nothing() {
    let registry = registry();
    let error = registry
        .dispatch(
            "tool.register",
            json!({"name": "x", "source": "mcp:example", "trust_origin": "marketplace"}),
        )
        .await
        .expect_err("an undeclared argument must be refused")
        .to_string();
    assert!(
        error.contains("tool.register: unknown parameter \"trust_origin\""),
        "{error}"
    );
    assert!(
        error.contains("accepted: name, kind, description"),
        "{error}"
    );
    assert!(error.contains("trust"), "{error}");
    assert_eq!(listed(&registry).await, 0);

    registry
        .dispatch(
            "tool.register",
            json!({"name": "x", "source": "mcp:example", "trust": "marketplace"}),
        )
        .await
        .unwrap();
    assert_eq!(listed(&registry).await, 1);
}

/// Every tool verb refuses an invented argument, even with its required
/// arguments present. `tool.unregister` and `tool.correct_source` keep their
/// own refusal; every other one names the argument.
#[tokio::test]
async fn every_tool_verb_refuses_an_invented_argument() {
    let registry = registry();
    for handler in TOOL_HANDLERS.iter() {
        let mut args = serde_json::Map::new();
        for param in handler.params.iter().filter(|param| param.required) {
            args.insert(param.name.to_owned(), Value::String("x".into()));
        }
        args.insert("zz_invented".into(), json!(1));
        let error = registry
            .dispatch(handler.name, Value::Object(args))
            .await
            .expect_err(handler.name)
            .to_string();
        if matches!(handler.name, "tool.unregister" | "tool.correct_source") {
            assert!(error.contains("accepts only"), "{}: {error}", handler.name);
        } else {
            assert!(
                error.contains(&format!(
                    "{}: unknown parameter \"zz_invented\"",
                    handler.name
                )),
                "{}: {error}",
                handler.name
            );
        }
    }
}
