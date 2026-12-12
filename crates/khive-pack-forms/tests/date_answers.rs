//! A date field takes an ISO 8601 calendar date written YYYY-MM-DD that exists in the proleptic
//! Gregorian calendar. forms.check lists any other answer to it under `unresolved_answers`, and
//! the line it would fill stays missing.

use khive_pack_forms::FormsPack;
use khive_runtime::{KhiveRuntime, PackRegistry, RuntimeConfig, VerbRegistry, VerbRegistryBuilder};
use khive_types::Pack;
use serde_json::{json, Value};

use khive_pack_kg as _;

const FORM: &str = "DATE-ANSWERS";
const REASON: &str = "a date field takes a date written YYYY-MM-DD";

struct Store {
    registry: VerbRegistry,
    _runtime: KhiveRuntime,
}

impl Store {
    fn new() -> Self {
        let packs = vec!["kg".to_owned(), FormsPack::NAME.to_owned()];
        let runtime = KhiveRuntime::new(RuntimeConfig {
            db_path: None,
            packs: packs.clone(),
            actor_id: Some("forms-reader".to_owned()),
            ..RuntimeConfig::no_embeddings()
        })
        .expect("in-memory runtime");
        let mut builder = VerbRegistryBuilder::new();
        builder.with_actor_id(Some("forms-reader".to_owned()));
        PackRegistry::register_packs(&packs, runtime.clone(), &mut builder)
            .expect("kg and forms are discovered through their factories");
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
            .dispatch(verb, params.clone())
            .await
            .unwrap_or_else(|e| panic!("{verb} {params}: {e}"))
    }

    async fn check(&self, date: Value) -> Value {
        self.call(
            "forms.check",
            json!({"forms": [FORM], "answers": {"Date of birth": date}}),
        )
        .await
    }
}

fn missing(result: &Value) -> usize {
    result["findings"]
        .as_array()
        .expect("findings")
        .iter()
        .filter(|finding| finding["kind"] == "missing")
        .count()
}

async fn store() -> Store {
    let store = Store::new();
    let reply = store
        .call(
            "forms.load",
            json!({"document": {
                "form_id": FORM, "revision": "1", "title": "Date answers",
                "source": {"url": "https://forms.example/date-answers.pdf", "sha256": "d".repeat(64)},
                "fields": [
                    {"name": "Date of birth", "definition": "The applicant's date of birth.", "value_type": "date"}
                ],
                "items": [
                    {"label": "Date of birth", "page": 1, "order": 1, "item_kind": "text", "filled_by": "applicant", "field": "Date of birth", "necessity": "required"}
                ]
            }}),
        )
        .await;
    assert_eq!(reply["loaded"], true, "{reply}");
    store
}

#[tokio::test(flavor = "multi_thread")]
async fn a_date_that_exists_written_yyyy_mm_dd_fills_the_line() {
    let store = store().await;
    for date in [
        json!("2024-02-29"),
        json!("1990-01-31"),
        json!(["2026-12-11"]),
    ] {
        let result = store.check(date.clone()).await;
        assert_eq!(result["unresolved_answers"], json!([]), "{date}: {result}");
        assert_eq!(missing(&result), 0, "{date}: {result}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn any_other_answer_to_a_date_field_is_unresolved_and_leaves_the_line_missing() {
    let store = store().await;
    for date in [
        json!("2026-02-30"),
        json!("2023-02-29"),
        json!("2026-13-01"),
        json!("next tuesday"),
        json!("2026-12-11T10:00:00Z"),
        json!(" 2026-12-11"),
        json!("2026-12-11 "),
        json!("2026-1-5"),
        json!("12/11/2026"),
        json!(20261211),
        json!(["2026-12-11", "tomorrow"]),
    ] {
        let result = store.check(date.clone()).await;
        assert_eq!(
            result["unresolved_answers"],
            json!([{"answer": "Date of birth", "reason": REASON}]),
            "{date}: {result}"
        );
        assert_eq!(missing(&result), 1, "{date}: {result}");
    }
}
