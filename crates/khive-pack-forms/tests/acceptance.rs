//! The forms pack's acceptance cases, run against an in-memory store with the
//! kg and forms packs installed.
//!
//! Two invented forms: A, an outgoing international wire, and B, a transfer
//! of securities. A third form, C, is filed instead of A, never with it.

use std::sync::Arc;

use async_trait::async_trait;
use khive_pack_forms::FormsPack;
use khive_runtime::{
    EmbedderProvider, EngineConfig, KhiveRuntime, PackRegistry, RuntimeConfig, RuntimeError,
    VerbRegistry, VerbRegistryBuilder,
};
use khive_types::{ErrorKind, Pack};
use lattice_embed::{EmbedError, EmbeddingModel, EmbeddingService};
use serde_json::{json, Value};

use khive_pack_kg as _;

const ACTOR: &str = "forms-reader";
const A: &str = "WIRE-1";
const A_KEY: &str = "form:WIRE-1@2026-01";
const B: &str = "TOA-1";
const B_KEY: &str = "form:TOA-1@2026-03";
const C: &str = "WIRE-2";
const RULE: &str = "If some assets, complete Section 3";

struct Store {
    registry: VerbRegistry,
    _runtime: KhiveRuntime,
}

/// The test embedding model: counts of each letter a to z, so wordings that
/// share letters point the same way, with no model weights to load.
const LETTERS: &str = "forms-letter-counts";
const LETTER_DIMS: usize = 26;

struct LetterService;

#[async_trait]
impl EmbeddingService for LetterService {
    async fn embed(
        &self,
        texts: &[String],
        _: EmbeddingModel,
    ) -> Result<Vec<Vec<f32>>, EmbedError> {
        Ok(texts
            .iter()
            .map(|text| {
                let mut counts = vec![0.0; LETTER_DIMS];
                for c in text.chars().flat_map(char::to_lowercase) {
                    if c.is_ascii_lowercase() {
                        counts[usize::from(c as u8 - b'a')] += 1.0;
                    }
                }
                counts
            })
            .collect())
    }

    fn supports_model(&self, _: EmbeddingModel) -> bool {
        true
    }

    fn name(&self) -> &'static str {
        LETTERS
    }
}

struct LetterProvider;

#[async_trait]
impl EmbedderProvider for LetterProvider {
    fn name(&self) -> &str {
        LETTERS
    }

    fn dimensions(&self) -> usize {
        LETTER_DIMS
    }

    async fn build(&self) -> Result<Arc<dyn EmbeddingService>, RuntimeError> {
        Ok(Arc::new(LetterService))
    }
}

impl Store {
    fn new() -> Self {
        Self::build(false)
    }

    /// A store whose runtime embeds with the letter-count model.
    fn with_letter_embedder() -> Self {
        Self::build(true)
    }

    fn build(embeds: bool) -> Self {
        let packs = vec!["kg".to_owned(), FormsPack::NAME.to_owned()];
        let mut config = RuntimeConfig {
            db_path: None,
            packs: packs.clone(),
            actor_id: Some(ACTOR.to_owned()),
            ..RuntimeConfig::no_embeddings()
        };
        if embeds {
            config.engines = Some(vec![EngineConfig {
                name: LETTERS.to_owned(),
                weight: 1.0,
                dims: Some(LETTER_DIMS as i64),
            }]);
        }
        let runtime = KhiveRuntime::new(config).expect("in-memory runtime");
        if embeds {
            runtime
                .try_register_embedder(LetterProvider)
                .expect("the letter-count model registers");
        }
        let mut builder = VerbRegistryBuilder::new();
        builder.with_actor_id(Some(ACTOR.to_owned()));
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

    async fn refused(&self, verb: &str, params: Value) -> String {
        match self.registry.dispatch(verb, params.clone()).await {
            Ok(reply) => panic!("{verb} {params} was accepted: {reply}"),
            Err(error) => error.to_string(),
        }
    }
}

fn item(label: &str, page: u32, order: u32, item_kind: &str, field: &str) -> Value {
    json!({
        "label": label,
        "page": page,
        "order": order,
        "item_kind": item_kind,
        "filled_by": "customer",
        "field": field,
    })
}

#[tokio::test(flavor = "multi_thread")]
async fn boolean_and_list_fields_survive_views_check_export_and_replay() {
    let source = Store::new();
    source
        .call(
            "forms.load",
            json!({"document": {
                "form_id": "VALUE-TYPES", "revision": "1", "title": "Value types",
                "source": {"url": "https://forms.example/values.pdf", "sha256": "a".repeat(64)},
                "fields": [
                    {"name": "Confirmed", "definition": "Whether the details are confirmed.", "value_type": "boolean"},
                    {"name": "Entries", "definition": "The entries provided.", "value_type": "list"}
                ],
                "items": [
                    {"label": "Confirmed", "page": 1, "order": 1, "item_kind": "text", "filled_by": "customer", "field": "Confirmed", "necessity": "not_stated"},
                    {"label": "Entries", "page": 1, "order": 2, "item_kind": "text", "filled_by": "customer", "field": "Entries", "necessity": "required"}
                ]
            }}),
        )
        .await;
    for (name, value_type) in [("Confirmed", "boolean"), ("Entries", "list")] {
        let view = source
            .call("forms.neighbourhood", json!({"node": name}))
            .await;
        assert_eq!(view["field"]["value_type"], value_type, "{view}");
    }
    let exported = source.call("forms.export", json!({})).await;
    assert_eq!(exported["format"], "khive.forms/3");
    for marker in ["khive.forms/1", "khive.forms/2"] {
        let target = Store::new();
        let before = target.call("forms.export", json!({})).await;
        let mut downgraded = exported.clone();
        downgraded["format"] = json!(marker);
        let error = target
            .refused("forms.replay", json!({"document": downgraded}))
            .await;
        assert!(
            error.contains("require") && error.contains("document format"),
            "{error}"
        );
        assert_eq!(target.call("forms.export", json!({})).await, before);
    }
    let target = Store::new();
    target
        .call("forms.replay", json!({"document": exported.clone()}))
        .await;
    assert_eq!(target.call("forms.export", json!({})).await, exported);
    for store in [&source, &target] {
        for (boolean, list) in [
            (json!(false), json!([])),
            (json!(true), json!(["first", 2, false, {"name": "third"}])),
        ] {
            let result = store
                .call(
                    "forms.check",
                    json!({"forms": ["VALUE-TYPES"], "answers": {
                        "Confirmed": boolean, "Entries": list
                    }}),
                )
                .await;
            assert_eq!(result["unresolved_answers"], json!([]), "{result}");
            assert_eq!(result["unplaced_answers"], json!([]), "{result}");
            assert_eq!(result["findings"], json!([]), "{result}");
            assert_eq!(result["consistent"], true, "{result}");
        }
    }
}

/// A value of another JSON type on a boolean or list field is not an answer: it is listed under
/// unresolved_answers with the reason and the required line still reads missing. true and ["a"]
/// are the controls.
#[tokio::test(flavor = "multi_thread")]
async fn mistyped_boolean_and_list_answers_leave_the_line_missing() {
    let store = Store::new();
    store
        .call(
            "forms.load",
            json!({"document": {
                "form_id": "VALUE-TYPES-REQUIRED", "revision": "1", "title": "Value types required",
                "source": {"url": "https://forms.example/values-required.pdf", "sha256": "c".repeat(64)},
                "fields": [
                    {"name": "Confirmed", "definition": "Whether the details are confirmed.", "value_type": "boolean"},
                    {"name": "Entries", "definition": "The entries provided.", "value_type": "list"}
                ],
                "items": [
                    {"label": "Confirmed", "page": 1, "order": 1, "item_kind": "text", "filled_by": "customer", "field": "Confirmed", "necessity": "required"},
                    {"label": "Entries", "page": 1, "order": 2, "item_kind": "text", "filled_by": "customer", "field": "Entries", "necessity": "required"}
                ]
            }}),
        )
        .await;
    let check = |confirmed: Value, entries: Value| {
        let store = &store;
        async move {
            store
                .call(
                    "forms.check",
                    json!({"forms": ["VALUE-TYPES-REQUIRED"], "answers": {
                        "Confirmed": confirmed, "Entries": entries
                    }}),
                )
                .await
        }
    };
    let missing = |result: &Value| {
        result["findings"]
            .as_array()
            .expect("findings")
            .iter()
            .filter(|finding| finding["kind"] == "missing")
            .count()
    };

    let control = check(json!(true), json!(["a"])).await;
    assert_eq!(control["unresolved_answers"], json!([]), "{control}");
    assert_eq!(missing(&control), 0, "{control}");

    for (confirmed, entries, field, reason) in [
        (
            json!("yes"),
            json!(["a"]),
            "Confirmed",
            "a boolean field takes true or false",
        ),
        (
            json!(true),
            json!("a"),
            "Entries",
            "a list field takes a list of values",
        ),
    ] {
        let result = check(confirmed, entries).await;
        assert_eq!(
            result["unresolved_answers"],
            json!([{"answer": field, "reason": reason}]),
            "{result}"
        );
        assert_eq!(missing(&result), 1, "{result}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn list_constraints_compare_element_types_and_values() {
    for must in ["match", "differ"] {
        let store = Store::new();
        store
            .call(
                "forms.load",
                json!({"document": {
                    "form_id": "LIST-COMPARISON", "revision": "1", "title": "List comparison",
                    "source": {"url": "https://forms.example/list.pdf", "sha256": "b".repeat(64)},
                    "fields": [{"name": "Entries", "definition": "The entries provided.", "value_type": "list"}],
                    "items": [
                        {"label": "First", "page": 1, "order": 1, "item_kind": "text", "filled_by": "customer", "field": "Entries", "state": "first", "necessity": "required"},
                        {"label": "Second", "page": 1, "order": 2, "item_kind": "text", "filled_by": "customer", "field": "Entries", "state": "second", "necessity": "required"}
                    ],
                    "constraints": [{"must": must, "lines": [
                        {"field": "Entries", "state": "first"},
                        {"field": "Entries", "state": "second"}
                    ]}]
                }}),
            )
            .await;

        let absent = store
            .call("forms.check", json!({"forms": ["LIST-COMPARISON"]}))
            .await;
        let missing = absent["findings"].as_array().expect("findings");
        assert_eq!(missing.len(), 2, "{absent}");
        assert!(missing.iter().all(|finding| finding["kind"] == "missing"));

        for (first, second, equal) in [
            (json!([]), json!([[]]), false),
            (json!([]), json!(["[]"]), false),
            (json!([[]]), json!(["[]"]), false),
            (json!([true]), json!(["true"]), false),
            (json!([false]), json!(["false"]), false),
            (json!([{"id": 1}]), json!(["{\"id\":1}"]), false),
            (json!([2]), json!(["2"]), false),
            (json!(""), json!("[]"), false),
            (json!(""), json!(""), true),
            (json!("[]"), json!(["[]"]), false),
            (json!([]), json!([]), true),
            (
                json!([false, 2, {"key": [1, true]}]),
                json!([false, 2, {"key": [1, true]}]),
                true,
            ),
        ] {
            let result = store
                .call(
                    "forms.check",
                    json!({"forms": ["LIST-COMPARISON"], "answers": [
                        {"field": "Entries", "state": "first", "value": first.clone()},
                        {"field": "Entries", "state": "second", "value": second.clone()}
                    ]}),
                )
                .await;
            // A value that is not a list is not an answer for the list field, so it is listed
            // as unresolved and never compared.
            let mistyped = [&first, &second]
                .iter()
                .filter(|value| !value.is_array())
                .count();
            if mistyped > 0 {
                let unresolved = result["unresolved_answers"]
                    .as_array()
                    .expect("unresolved answers");
                assert_eq!(unresolved.len(), mistyped, "{result}");
                assert!(
                    result["findings"]
                        .as_array()
                        .expect("findings")
                        .iter()
                        .all(|finding| finding["kind"] != "constraint_unmet"),
                    "{result}"
                );
                continue;
            }
            assert_eq!(result["unresolved_answers"], json!([]), "{result}");
            assert_eq!(result["unplaced_answers"], json!([]), "{result}");
            assert_eq!(result["constraints_unchecked"], json!([]), "{result}");
            let findings = result["findings"].as_array().expect("findings");
            let violated = (must == "match") != equal;
            assert_eq!(findings.len(), usize::from(violated), "{result}");
            if violated {
                assert_eq!(findings[0]["kind"], "constraint_unmet", "{result}");
                assert_eq!(findings[0]["must"], must, "{result}");
            }
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn list_answers_select_only_text_and_number_subjects() {
    let store = Store::new();
    store
        .call(
            "forms.load",
            json!({"document": {
                "form_id": "LIST-SELECTION", "revision": "1", "title": "Select subjects",
                "source": {"url": "https://forms.example/selection.pdf", "sha256": "a".repeat(64)},
                "terms": {"kinds": ["party"], "roles": ["customer", "recipient"]},
                "subjects": [
                    {"id": "customer", "kind": "party", "role": "customer"},
                    {"id": "recipient", "kind": "party", "role": "recipient"}
                ],
                "fields": [{"name": "Selected recipients", "definition": "The recipients selected.", "value_type": "list"}],
                "items": [{"label": "Recipients", "page": 1, "order": 1, "item_kind": "text", "filled_by": "customer", "about": "customer", "field": "Selected recipients", "selects": ["recipient"], "necessity": "required"}]
            }}),
        )
        .await;

    for value in [
        json!([]),
        json!(["recipient"]),
        json!(["recipient", true, false, null, [], {"id": "other"}]),
    ] {
        let result = store
            .call(
                "forms.check",
                json!({"forms": ["LIST-SELECTION"], "answers": [
                    {"subject": "customer", "field": "Selected recipients", "value": value}
                ]}),
            )
            .await;
        assert_eq!(result["unresolved_answers"], json!([]), "{result}");
        assert_eq!(result["unplaced_answers"], json!([]), "{result}");
        assert_eq!(result["findings"], json!([]), "{result}");
        assert_eq!(result["consistent"], true, "{result}");
    }

    for value in [json!(["unknown"]), json!([42])] {
        let result = store
            .call(
                "forms.check",
                json!({"forms": ["LIST-SELECTION"], "answers": [
                    {"subject": "customer", "field": "Selected recipients", "value": value}
                ]}),
            )
            .await;
        let findings = result["findings"].as_array().expect("findings");
        assert!(
            findings
                .iter()
                .any(|finding| finding["kind"] == "subject_outside_selection"),
            "{result}"
        );
        assert!(
            findings.iter().any(|finding| finding["kind"] == "missing"),
            "{result}"
        );
        assert_eq!(result["consistent"], false, "{result}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn list_constraints_normalize_text_items_and_keep_types() {
    for comparison in ["exact", "folded", "digits", "key"] {
        for must in ["match", "differ"] {
            let store = Store::new();
            store
                .call(
                    "forms.load",
                    json!({"document": {
                        "form_id": "NORMALIZED-LISTS", "revision": "1", "title": "Normalized lists",
                        "source": {"url": "https://forms.example/normalized.pdf", "sha256": "c".repeat(64)},
                        "fields": [
                            {"name": "Entries", "definition": "The entries provided.", "value_type": "list", "comparison": comparison},
                            {"name": "Confirmed", "definition": "Whether the details are confirmed.", "value_type": "boolean", "comparison": comparison},
                            {"name": "Reference", "definition": "The reference provided.", "value_type": "text", "comparison": comparison}
                        ],
                        "items": [
                            {"label": "First entries", "page": 1, "order": 1, "item_kind": "text", "filled_by": "customer", "field": "Entries", "state": "first", "necessity": "not_stated"},
                            {"label": "Second entries", "page": 1, "order": 2, "item_kind": "text", "filled_by": "customer", "field": "Entries", "state": "second", "necessity": "not_stated"},
                            {"label": "First confirmation", "page": 1, "order": 3, "item_kind": "text", "filled_by": "customer", "field": "Confirmed", "state": "first", "necessity": "not_stated"},
                            {"label": "Second confirmation", "page": 1, "order": 4, "item_kind": "text", "filled_by": "customer", "field": "Confirmed", "state": "second", "necessity": "not_stated"},
                            {"label": "First reference", "page": 1, "order": 5, "item_kind": "text", "filled_by": "customer", "field": "Reference", "state": "first", "necessity": "not_stated"},
                            {"label": "Second reference", "page": 1, "order": 6, "item_kind": "text", "filled_by": "customer", "field": "Reference", "state": "second", "necessity": "not_stated"}
                        ],
                        "constraints": [
                            {"must": must, "lines": [{"field": "Entries", "state": "first"}, {"field": "Entries", "state": "second"}]},
                            {"must": must, "lines": [{"field": "Confirmed", "state": "first"}, {"field": "Confirmed", "state": "second"}]},
                            {"must": must, "lines": [{"field": "Reference", "state": "first"}, {"field": "Reference", "state": "second"}]}
                        ]
                    }}),
                )
                .await;

            let mut cases = vec![
                (
                    "Entries",
                    json!([]),
                    json!("[]"),
                    if comparison == "digits" {
                        None
                    } else {
                        Some(false)
                    },
                ),
                (
                    "Confirmed",
                    json!(false),
                    json!("false"),
                    if comparison == "digits" {
                        None
                    } else {
                        Some(false)
                    },
                ),
                ("Reference", json!(2), json!("2"), Some(true)),
            ];
            match comparison {
                "exact" => cases.extend([
                    ("Entries", json!([" Alice "]), json!(["Alice"]), Some(true)),
                    ("Entries", json!([false]), json!(["false"]), Some(false)),
                    ("Entries", json!([2]), json!(["2"]), Some(false)),
                ]),
                "folded" => cases.extend([
                    (
                        "Entries",
                        json!([" Alice  SMITH "]),
                        json!(["alice smith"]),
                        Some(true),
                    ),
                    ("Entries", json!([false]), json!(["false"]), Some(false)),
                    ("Entries", json!([2]), json!(["2"]), Some(false)),
                ]),
                "digits" => cases.extend([
                    (
                        "Entries",
                        json!(["AB-12", " 34 "]),
                        json!(["12", "34"]),
                        Some(true),
                    ),
                    (
                        "Entries",
                        json!(["12", "n/a"]),
                        json!(["12", "n/a"]),
                        Some(true),
                    ),
                    (
                        "Entries",
                        json!(["12", "n/a"]),
                        json!(["12", ""]),
                        Some(true),
                    ),
                    (
                        "Entries",
                        json!(["12", "n/a"]),
                        json!(["12", "34"]),
                        Some(false),
                    ),
                    ("Reference", json!("n/a"), json!("34"), None),
                    ("Entries", json!([2]), json!(["2"]), Some(false)),
                    ("Entries", json!([false]), json!(["false"]), None),
                    ("Entries", json!([]), json!([]), None),
                    ("Entries", json!([]), json!("[1]"), None),
                    ("Confirmed", json!(false), json!(false), None),
                    ("Confirmed", json!(false), json!("0"), None),
                ]),
                "key" => cases.push(("Entries", json!(["first"]), json!(["second"]), Some(true))),
                _ => unreachable!(),
            }
            if comparison != "key" {
                cases.extend([
                    ("Entries", json!([false, 2]), json!([false, 2]), Some(true)),
                    ("Entries", json!([false, 2]), json!([true, 2]), Some(false)),
                    ("Entries", json!([false, 2]), json!([false, 3]), Some(false)),
                ]);
            }
            for (field, first, second, equal) in cases {
                let result = store
                    .call(
                        "forms.check",
                        json!({"forms": ["NORMALIZED-LISTS"], "answers": [
                            {"field": field, "state": "first", "value": first.clone(), "key": "same"},
                            {"field": field, "state": "second", "value": second.clone(), "key": "same"}
                        ]}),
                    )
                    .await;
                // A value of another JSON type on a list or boolean field is not an answer: it
                // is listed as unresolved and never compared.
                let mistyped = [&first, &second]
                    .iter()
                    .filter(|value| match field {
                        "Entries" => !value.is_array(),
                        "Confirmed" => !value.is_boolean(),
                        _ => false,
                    })
                    .count();
                if mistyped > 0 {
                    let unresolved = result["unresolved_answers"]
                        .as_array()
                        .expect("unresolved answers");
                    assert_eq!(unresolved.len(), mistyped, "{comparison} {field}: {result}");
                    assert!(
                        result["findings"]
                            .as_array()
                            .expect("findings")
                            .iter()
                            .all(|finding| finding["kind"] != "constraint_unmet"),
                        "{comparison} {field}: {result}"
                    );
                    continue;
                }
                assert_eq!(
                    result["unresolved_answers"],
                    json!([]),
                    "{comparison} {field}: {result}"
                );
                assert_eq!(
                    result["unplaced_answers"],
                    json!([]),
                    "{comparison} {field}: {result}"
                );
                let findings = result["findings"].as_array().expect("findings");
                let unchecked = result["constraints_unchecked"]
                    .as_array()
                    .expect("unchecked constraints");
                if let Some(equal) = equal {
                    assert!(unchecked.is_empty(), "{comparison} {field}: {result}");
                    let violated = (must == "match") != equal;
                    assert_eq!(
                        findings.len(),
                        usize::from(violated),
                        "{comparison} {field}: {result}"
                    );
                    if violated {
                        assert_eq!(findings[0]["kind"], "constraint_unmet", "{result}");
                        assert_eq!(findings[0]["must"], must, "{result}");
                    }
                } else {
                    assert!(findings.is_empty(), "{comparison} {field}: {result}");
                    assert_eq!(unchecked.len(), 1, "{comparison} {field}: {result}");
                    assert!(
                        unchecked[0]["reason"].as_str().is_some_and(|reason| reason
                            .contains("compare by digits, and an answer to them holds no digit")),
                        "{result}"
                    );
                    assert_eq!(result["consistent"], false, "{result}");
                }
            }
            if comparison == "key" {
                let result = store
                    .call(
                        "forms.check",
                        json!({"forms": ["NORMALIZED-LISTS"], "answers": [
                            {"field": "Entries", "state": "first", "value": ["same"], "key": "first"},
                            {"field": "Entries", "state": "second", "value": ["same"], "key": "second"}
                        ]}),
                    )
                    .await;
                assert_eq!(result["constraints_unchecked"], json!([]), "{result}");
                assert_eq!(
                    result["findings"].as_array().expect("findings").len(),
                    usize::from(must == "match"),
                    "{result}"
                );
                let missing_key = store
                    .call(
                        "forms.check",
                        json!({"forms": ["NORMALIZED-LISTS"], "answers": [
                            {"field": "Entries", "state": "first", "value": ["same"]},
                            {"field": "Entries", "state": "second", "value": ["same"], "key": "second"}
                        ]}),
                    )
                    .await;
                assert_eq!(missing_key["findings"], json!([]), "{missing_key}");
                let unchecked = missing_key["constraints_unchecked"]
                    .as_array()
                    .expect("unchecked constraints");
                assert_eq!(unchecked.len(), 1, "{missing_key}");
                assert!(
                    unchecked[0]["reason"]
                        .as_str()
                        .is_some_and(|reason| reason.contains("compare by key")),
                    "{missing_key}"
                );
            }
        }
    }
}

fn form_a() -> Value {
    json!({
        "form_id": A,
        "revision": "2026-01",
        "title": "Outgoing international wire",
        "source": {"url": "https://forms.example/wire-1.pdf", "sha256": "1".repeat(64)},
        "issuer": {"name": "Example Bank", "jurisdiction": "US"},
        "fields": [
            {"name": "sender name", "definition": "Full legal name of the person sending the money.", "value_type": "text"},
            {"name": "sender account number", "definition": "Number of the account the money is taken from.", "value_type": "identifier"},
            {"name": "recipient name", "definition": "Full legal name of the person receiving the money.", "value_type": "text"},
            {"name": "recipient account number", "definition": "Number of the recipient's account at the receiving bank.", "value_type": "identifier"},
            {"name": "recipient bank identifier", "definition": "Code that identifies the receiving bank.", "value_type": "identifier"},
            {"name": "amount", "definition": "Sum of money to send.", "value_type": "amount"},
            {
                "name": "fee paid by",
                "definition": "Who pays the transfer fees.",
                "value_type": "choice",
                "exclusive": true,
                "values": [
                    {"name": "sender", "definition": "The sender pays every fee."},
                    {"name": "recipient", "definition": "The recipient pays every fee."},
                    {"name": "shared", "definition": "Each side pays its own bank's fees."}
                ]
            }
        ],
        "items": [
            item("Sender name", 1, 1, "text", "sender name"),
            item("Sender account number", 1, 2, "text", "sender account number"),
            item("Recipient name", 1, 3, "text", "recipient name"),
            item("Recipient account number", 1, 4, "text", "recipient account number"),
            item("Recipient bank identifier", 1, 5, "text", "recipient bank identifier"),
            item("Amount", 1, 6, "text", "amount"),
            item("Fee paid by", 1, 7, "choice", "fee paid by")
        ]
    })
}

fn form_b() -> Value {
    json!({
        "form_id": B,
        "revision": "2026-03",
        "title": "Transfer of securities",
        "source": {"url": "https://forms.example/toa-1.pdf", "sha256": "2".repeat(64)},
        "fields": [
            {"name": "delivering account number", "definition": "Number of the account the securities leave.", "value_type": "identifier"},
            {
                "name": "transfer",
                "definition": "How much of the account is transferred.",
                "value_type": "choice",
                "exclusive": true,
                "values": [
                    {"name": "all assets", "definition": "Every position in the account."},
                    {"name": "some assets", "definition": "Only the positions listed in Section 3."}
                ]
            },
            {"name": "assets to transfer", "definition": "The positions to move, one per line.", "value_type": "text"}
        ],
        "sections": [
            {"label": "Section 1", "order": 1},
            {"label": "Section 3", "order": 3}
        ],
        "items": [
            {"label": "Delivering account number", "page": 1, "order": 1, "item_kind": "text", "filled_by": "customer", "section": "Section 1", "field": "delivering account number"},
            {"label": "Transfer", "page": 1, "order": 2, "item_kind": "choice", "filled_by": "customer", "section": "Section 1", "field": "transfer"},
            {"label": "Assets to transfer", "page": 2, "order": 10, "item_kind": "text", "filled_by": "customer", "section": "Section 3", "field": "assets to transfer"}
        ],
        "rules": [
            {
                "text": RULE,
                "page": 2,
                "depends_on": [{"field": "transfer", "value": "some assets"}],
                "enables": [{"section": "Section 3"}]
            }
        ]
    })
}

fn form_c() -> Value {
    json!({
        "form_id": C,
        "revision": "2026-02",
        "title": "Domestic wire",
        "source": {"url": "https://forms.example/wire-2.pdf", "sha256": "3".repeat(64)},
        "fields": [
            {"name": "amount", "definition": "Sum of money to send.", "value_type": "amount"}
        ],
        "items": [item("Amount", 1, 1, "text", "amount")],
        "relations": [{"relation": "competes_with", "form": A}]
    })
}

fn assert_printed_identifiers(view: &Value) {
    assert_eq!(view["printed_number"], "  00-42  ", "{view}");
    assert_eq!(view["printed_edition"], " Rév. 03 / 2026 ", "{view}");
}

fn assert_no_printed_identifiers(view: &Value) {
    assert!(view.get("printed_number").is_none(), "{view}");
    assert!(view.get("printed_edition").is_none(), "{view}");
}

async fn assert_form_views(store: &Store) {
    let subjects = store.call("forms.subjects", json!({"form": A})).await;
    assert_printed_identifiers(&subjects["form"]);
    assert_eq!(subjects["form"]["form_id"], A);
    assert_eq!(subjects["form"]["revision"], "2026-01");

    let neighbourhood = store.call("forms.neighbourhood", json!({"node": A})).await;
    assert_printed_identifiers(&neighbourhood["node"]);
    let field = store
        .call(
            "forms.neighbourhood",
            json!({"node": "recipient account number", "depth": 2}),
        )
        .await;
    let related_form = field["nodes"]
        .as_array()
        .expect("related nodes")
        .iter()
        .find(|node| node["key"] == A_KEY)
        .expect("the form is related to its field");
    assert_printed_identifiers(related_form);

    let checked = store.call("forms.check", json!({"forms": [A]})).await;
    assert_printed_identifiers(&checked["forms"][0]);
    let resolved = store
        .call(
            "forms.resolve",
            json!({"text": A, "types": ["form"], "form": A}),
        )
        .await;
    assert_printed_identifiers(&resolved["form"]);
    assert_printed_identifiers(&resolved["hits"][0]);

    let subjects = store.call("forms.subjects", json!({"form": B})).await;
    assert_no_printed_identifiers(&subjects["form"]);
    let neighbourhood = store.call("forms.neighbourhood", json!({"node": B})).await;
    assert_no_printed_identifiers(&neighbourhood["node"]);
    let checked = store.call("forms.check", json!({"forms": [B]})).await;
    assert_no_printed_identifiers(&checked["forms"][0]);
}

#[tokio::test(flavor = "multi_thread")]
async fn printed_number_and_edition_survive_views_export_and_replay() {
    let source = Store::new();
    let mut document = form_a();
    document["printed_number"] = json!("  00-42  ");
    document["printed_edition"] = json!(" Rév. 03 / 2026 ");
    source
        .call("forms.load", json!({"document": document}))
        .await;
    source
        .call("forms.load", json!({"document": form_b()}))
        .await;
    assert_form_views(&source).await;

    let exported = source.call("forms.export", json!({})).await;
    let nodes = exported["nodes"].as_array().expect("export nodes");
    let printed = nodes
        .iter()
        .find(|node| node["key"] == A_KEY)
        .expect("form A");
    assert_printed_identifiers(&printed["properties"]);
    let plain = nodes
        .iter()
        .find(|node| node["key"] == B_KEY)
        .expect("form B");
    assert_no_printed_identifiers(&plain["properties"]);

    let target = Store::new();
    let replayed = target
        .call("forms.replay", json!({"document": exported.clone()}))
        .await;
    assert_eq!(replayed["replayed"], true, "{replayed}");
    assert_eq!(target.call("forms.export", json!({})).await, exported);
    assert_form_views(&target).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn printed_identifiers_must_be_text() {
    let store = Store::new();
    let before = store.call("forms.export", json!({})).await;
    for key in ["printed_number", "printed_edition"] {
        for value in [
            json!(42),
            json!(false),
            json!(["42"]),
            json!({"text": "42"}),
        ] {
            let mut document = form_a();
            document[key] = value;
            let message = store
                .refused("forms.load", json!({"document": document}))
                .await;
            assert!(message.contains(key), "{message}");
        }
    }
    assert_eq!(store.call("forms.export", json!({})).await, before);
}

#[tokio::test(flavor = "multi_thread")]
async fn printed_identifiers_are_independently_optional() {
    for (present, absent) in [
        ("printed_number", "printed_edition"),
        ("printed_edition", "printed_number"),
    ] {
        let store = Store::new();
        let mut document = form_a();
        document[present] = json!("");
        document[absent] = Value::Null;
        store
            .call("forms.load", json!({"document": document}))
            .await;
        let subjects = store.call("forms.subjects", json!({"form": A})).await;
        assert_eq!(subjects["form"][present], "", "{subjects}");
        assert!(subjects["form"].get(absent).is_none(), "{subjects}");
    }
}

fn field_hits(reply: &Value) -> Vec<&Value> {
    reply["hits"]
        .as_array()
        .expect("hits")
        .iter()
        .filter(|hit| hit["type"] == "field")
        .collect()
}

fn texts(list: &Value, key: &str) -> Vec<String> {
    list.as_array()
        .expect("a list")
        .iter()
        .map(|entry| entry[key].as_str().expect("a string").to_owned())
        .collect()
}

/// The store after each case, built up in order.
struct Scenario {
    store: Store,
    loaded_a: Value,
    loaded_b: Value,
    added_b: Option<Value>,
}

impl Scenario {
    /// Case 1, then B loaded (the setup case 2 needs).
    async fn loaded() -> Self {
        let store = Store::new();
        let loaded_a = store
            .call("forms.load", json!({"document": form_a()}))
            .await;
        let loaded_b = store
            .call("forms.load", json!({"document": form_b()}))
            .await;
        Self {
            store,
            loaded_a,
            loaded_b,
            added_b: None,
        }
    }

    /// Case 2: B's recipient account number.
    async fn add_recipient_account(&mut self) -> Value {
        let reply = self
            .store
            .call(
                "forms.add_item",
                json!({
                    "form": B,
                    "item": {"label": "Recipient account number", "page": 1, "order": 3, "item_kind": "text", "filled_by": "customer", "section": "Section 1"},
                    "field": {"name": "recipient account number", "definition": "Number of the account at the receiving firm.", "value_type": "identifier"}
                }),
            )
            .await;
        self.added_b = Some(reply.clone());
        reply
    }

    /// Case 3: the answer is "different".
    async fn split(&mut self) -> Value {
        let added = self.add_recipient_account().await;
        self.store
            .call(
                "forms.split",
                json!({
                    "field": "recipient account number",
                    "item": added["item"]["id"],
                    "existing_name": "recipient bank account number",
                    "new_name": "recipient brokerage account number",
                    "new_definition": "Number of the recipient's account at the receiving brokerage firm."
                }),
            )
            .await
    }

    /// Case 4: B's account holder name is A's sender name.
    async fn same_holder(&self) -> Value {
        self.store
            .call(
                "forms.add_item",
                json!({
                    "form": B,
                    "item": {"label": "Account holder name", "page": 1, "order": 4, "item_kind": "text", "filled_by": "customer", "section": "Section 1"},
                    "same_as": "sender name"
                }),
            )
            .await
    }

    /// Cases 1 to 4 done, C loaded and competing with A.
    async fn full() -> Self {
        let mut scenario = Self::loaded().await;
        scenario.split().await;
        scenario.same_holder().await;
        scenario
            .store
            .call("forms.load", json!({"document": form_c()}))
            .await;
        scenario
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn case_1_loading_a_into_an_empty_namespace() {
    let store = Store::new();
    let reply = store
        .call("forms.load", json!({"document": form_a()}))
        .await;
    assert_eq!(reply["loaded"], true, "{reply}");
    assert_eq!(reply["form"]["key"], A_KEY);
    let counts = &reply["counts"];
    assert_eq!(counts["forms"], 1, "{reply}");
    assert_eq!(counts["items"], 7, "{reply}");
    assert_eq!(counts["fields"], 7, "{reply}");
    assert_eq!(counts["values"], 3, "{reply}");
    assert_eq!(reply["warnings"], json!([]), "{reply}");

    let lint = store.call("forms.lint", json!({})).await;
    assert_eq!(lint["unbound_items"], json!([]), "{lint}");
    assert_eq!(lint["missing_required"], json!([]), "{lint}");
    assert_eq!(lint["missing_source"], json!([]), "{lint}");

    let again = store
        .call("forms.load", json!({"document": form_a()}))
        .await;
    assert_eq!(
        again,
        json!({
            "loaded": false, "form": {"id": reply["form"]["id"], "key": A_KEY},
            "counts": {
                "forms": 0, "document_types": 0, "issuers": 0, "sections": 0, "items": 0,
                "fields": 0, "fields_reused": 0, "aliases_added": 0, "values": 0, "rules": 0,
                "relations": 0, "relations_pending": 0, "relations_completed": 0, "subjects": 0, "terms": 0
            },
            "items": [], "warnings": [format!("{A_KEY} is already loaded; nothing changed")]
        })
    );
    let holder = store
        .call(
            "get",
            json!({"kind": "concept", "key": "forms/form/WIRE-1@2026-01"}),
        )
        .await;
    assert_eq!(holder["id"], reply["form"]["id"]);
    assert_eq!(holder["entity_type"], "form");
    assert_eq!(
        reply["document_type"]["minted"], true,
        "a form that declares no document type gets one minted from its own id: {reply}"
    );
    let export = store.call("forms.export", json!({})).await;
    assert_eq!(
        export["nodes"].as_array().expect("nodes").len(),
        1 + 1 + 1 + 7 + 7 + 3,
        "one issuer, one document type, one form, seven items, seven fields, three values: {export}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn occupied_form_revision_key_refuses_the_load_without_writing() {
    let store = Store::new();
    let key = "forms/form/X@1";
    let holder = store.call("create", json!({
        "kind": "concept", "name": "Revision key holder", "key": key, "skip_dedup_check": true
    })).await;
    let holder_id = holder["id"].as_str().expect("keyed concept id");
    let before = store.call("forms.export", json!({})).await;
    assert_eq!(before["nodes"], json!([]));

    let mut document = form_a();
    document["form_id"] = json!("X");
    document["revision"] = json!("1");
    let error = store
        .registry
        .dispatch("forms.load", json!({"document": document}))
        .await
        .expect_err("a plain concept already holds the revision key");
    let RuntimeError::Khive(error) = error else {
        panic!("typed conflict expected, got {error:?}");
    };
    assert_eq!(error.kind(), ErrorKind::Conflict);
    let details = error.details().expect("key conflict details");
    assert_eq!(details.get("reason"), Some("key_conflict"));
    assert_eq!(details.get("key"), Some(key));
    assert_eq!(details.get("existing_id"), Some(holder_id));

    // The export contains all form, item and field nodes, together with their edges.
    let after = store.call("forms.export", json!({})).await;
    assert_eq!(after, before);
    let still_held = store
        .call("get", json!({"kind": "concept", "key": key}))
        .await;
    assert_eq!(still_held["id"], holder["id"]);
    assert_eq!(still_held["name"], "Revision key holder");
}

/// A form id or revision holding `@` is refused before anything is written: `@` joins the two
/// in a form key, so `A@B` at revision `C` and `A` at revision `B@C` would be one key.
#[tokio::test(flavor = "multi_thread")]
async fn a_form_id_or_revision_holding_the_key_separator_is_refused_without_writing() {
    let store = Store::new();
    for (form_id, revision, named) in [("A@B", "C", "form_id"), ("A", "B@C", "revision")] {
        let mut document = form_a();
        document["form_id"] = json!(form_id);
        document["revision"] = json!(revision);
        let error = store
            .registry
            .dispatch("forms.load", json!({"document": document}))
            .await
            .expect_err("an id holding the separator is refused");
        let message = error.to_string();
        assert!(
            message.contains("form_key_separator") && message.contains(named),
            "{form_id}@{revision}: {message}"
        );
    }
    let export = store.call("forms.export", json!({})).await;
    assert_eq!(export["nodes"], json!([]), "{export}");

    // The same document under a plain id loads.
    let loaded = store
        .call("forms.load", json!({"document": form_a()}))
        .await;
    assert_eq!(loaded["loaded"], true, "{loaded}");
}

#[tokio::test(flavor = "multi_thread")]
async fn two_loads_of_one_document_started_together_load_it_once() {
    let store = Store::new();
    let (one, two) = tokio::join!(
        store.call("forms.load", json!({"document": form_a()})),
        store.call("forms.load", json!({"document": form_a()})),
    );
    let loaded = [&one, &two]
        .iter()
        .filter(|reply| reply["loaded"] == true)
        .count();
    assert_eq!(loaded, 1, "exactly one load writes: {one} {two}");
    assert_eq!(one["form"]["id"], two["form"]["id"], "{one} {two}");
    let export = store.call("forms.export", json!({})).await;
    let forms = export["nodes"]
        .as_array()
        .expect("nodes")
        .iter()
        .filter(|node| node["type"] == "form")
        .count();
    assert_eq!(forms, 1, "{export}");
}

#[tokio::test(flavor = "multi_thread")]
async fn case_2_adding_bs_recipient_account_number_returns_as_field() {
    let mut scenario = Scenario::loaded().await;
    assert_eq!(scenario.loaded_b["loaded"], true, "{}", scenario.loaded_b);
    let reply = scenario.add_recipient_account().await;
    assert_eq!(reply["status"], "match", "{reply}");
    let candidates = reply["candidates"].as_array().expect("candidates");
    assert_eq!(candidates.len(), 1, "{reply}");
    assert_eq!(candidates[0]["name"], "recipient account number");
    assert_eq!(
        candidates[0]["definition"],
        "Number of the recipient's account at the receiving bank."
    );
    let a_item = scenario.loaded_a["items"]
        .as_array()
        .expect("items")
        .iter()
        .find(|i| i["label"] == "Recipient account number")
        .expect("A's item");
    assert_eq!(a_item["field"], "recipient account number");
}

#[tokio::test(flavor = "multi_thread")]
async fn case_3_different_splits_the_field_under_a_general_one() {
    let mut scenario = Scenario::loaded().await;
    let split = scenario.split().await;
    assert_eq!(split["status"], "split", "{split}");
    let store = &scenario.store;

    let general = store
        .call(
            "forms.neighbourhood",
            json!({"node": split["general"]["id"]}),
        )
        .await;
    assert_eq!(general["field"]["general"], true, "{general}");
    let mut narrower = general["narrower"]
        .as_array()
        .expect("narrower")
        .iter()
        .map(|n| n.as_str().expect("name").to_owned())
        .collect::<Vec<_>>();
    narrower.sort();
    assert_eq!(
        narrower,
        [
            "recipient bank account number",
            "recipient brokerage account number"
        ]
    );

    let resolved = store
        .call("forms.resolve", json!({"text": "recipient account number"}))
        .await;
    assert_eq!(resolved["ambiguous"], true, "{resolved}");

    for (name, form) in [
        ("recipient bank account number", A_KEY),
        ("recipient brokerage account number", B_KEY),
    ] {
        let field = store
            .call("forms.neighbourhood", json!({"node": name}))
            .await;
        let asked_by = field["asked_by"].as_array().expect("asked_by");
        assert_eq!(asked_by.len(), 1, "{name}: {field}");
        assert_eq!(asked_by[0]["form"], form, "{name}: {field}");
        assert_eq!(
            asked_by[0]["item"], "Recipient account number",
            "the item keeps the form's words: {field}"
        );
        assert_eq!(
            field["general"],
            json!(["recipient account number"]),
            "{field}"
        );
    }

    let a_item = scenario.loaded_a["items"]
        .as_array()
        .expect("items")
        .iter()
        .find(|i| i["label"] == "Recipient account number")
        .expect("A's item")["id"]
        .clone();
    let a_item = store
        .call("forms.neighbourhood", json!({"node": a_item}))
        .await;
    assert_eq!(
        a_item["node"]["name"], "Recipient account number",
        "{a_item}"
    );

    let renamed = store
        .call(
            "forms.neighbourhood",
            json!({"node": "recipient bank account number"}),
        )
        .await;
    let aliases = renamed["field"]["aliases"].as_array().expect("aliases");
    assert!(
        !aliases.contains(&json!("recipient account number")),
        "the shared wording moves to the general field: {renamed}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn split_uses_the_matched_alias_even_when_the_field_is_named_by_id() {
    let store = Store::new();
    store
        .call("forms.load", json!({"document": {
            "form_id": "ADDRESS", "revision": "1", "title": "Delivery details",
            "source": {"url": "https://forms.example/address.pdf", "sha256": "9".repeat(64)},
            "fields": [{"name": "postal address", "aliases": ["contact address", "mailing address"],
                "definition": "Where to deliver a letter.", "value_type": "text"}],
            "items": [item("Delivery address", 1, 1, "text", "postal address")]
        }}))
        .await;
    let added = store
        .call("forms.add_item", json!({
            "form": "ADDRESS",
            "item": {"label": "Address for replies", "page": 1, "order": 2, "item_kind": "text", "filled_by": "customer"},
            "field": {"name": "contact address", "definition": "Where to send an email reply.", "value_type": "text"}
        }))
        .await;
    assert_eq!(added["status"], "match", "{added}");
    let existing = &added["candidates"][0]["id"];
    let item_id = &added["item"]["id"];
    assert!(existing.is_string() && item_id.is_string(), "{added}");
    let split = store
        .call(
            "forms.split",
            json!({
                "field": existing, "item": item_id,
                "existing_name": "letter delivery address", "new_name": "reply email",
                "new_definition": "Where to send an email reply."
            }),
        )
        .await;
    assert_eq!(split["general"]["name"], "contact address", "{split}");
    assert_eq!(&split["existing"]["id"], existing, "{split}");
    assert_eq!(&split["item"]["id"], item_id, "{split}");
    let general = store
        .call("forms.neighbourhood", json!({"node": "contact address"}))
        .await;
    assert_eq!(general["node"]["id"], split["general"]["id"], "{general}");
    assert_eq!(
        general["narrower"],
        json!(["letter delivery address", "reply email"]),
        "{general}"
    );
    let kept = store
        .call("forms.neighbourhood", json!({"node": "mailing address"}))
        .await;
    assert_eq!(&kept["node"]["id"], existing, "{kept}");
    let form = store
        .call("forms.neighbourhood", json!({"node": "ADDRESS"}))
        .await;
    assert_eq!(
        form["outline"][0]["field"], "letter delivery address",
        "{form}"
    );
    assert_eq!(&form["outline"][1]["id"], item_id, "{form}");
    assert_eq!(form["outline"][1]["field"], "reply email", "{form}");
}

/// A field that already holds the split's existing name as an entity alias is
/// still split: the rename carries the field's alias set without that name, so
/// the alias never equals the name and the other aliases stay.
#[tokio::test(flavor = "multi_thread")]
async fn a_split_renames_a_field_holding_the_existing_name_as_an_alias() {
    let mut scenario = Scenario::loaded().await;
    let id = {
        let store = &scenario.store;
        let field = store
            .call(
                "forms.neighbourhood",
                json!({"node": "recipient account number"}),
            )
            .await;
        let id = field["node"]["id"].clone();
        assert!(id.is_string(), "{field}");
        store
            .call(
                "update",
                json!({"id": id, "add_aliases": ["recipient bank account number", "payee account"]}),
            )
            .await;
        id
    };
    let split = scenario.split().await;
    assert_eq!(split["status"], "split", "{split}");
    let got = scenario.store.call("get", json!({"id": id})).await;
    assert_eq!(got["name"], "recipient bank account number", "{got}");
    assert_eq!(
        got["aliases"],
        json!([{"alias": "payee account", "origin": "caller"}]),
        "{got}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn case_4_same_gives_one_field_two_aliases_two_items() {
    let scenario = Scenario::loaded().await;
    let reply = scenario.same_holder().await;
    assert_eq!(reply["status"], "same", "{reply}");
    assert_eq!(reply["alias_added"], "Account holder name", "{reply}");

    let field = scenario
        .store
        .call("forms.neighbourhood", json!({"node": "sender name"}))
        .await;
    assert_eq!(
        field["field"]["aliases"],
        json!(["sender name", "Account holder name"]),
        "{field}"
    );
    let mut forms = texts(&field["asked_by"], "form");
    forms.sort();
    assert_eq!(forms, [B_KEY, A_KEY], "{field}");
    let fields = scenario
        .store
        .call("forms.resolve", json!({"text": "account holder name"}))
        .await;
    let hits = field_hits(&fields);
    assert_eq!(hits.len(), 1, "{fields}");
    assert_eq!(hits[0]["name"], "sender name");
}

#[tokio::test(flavor = "multi_thread")]
async fn case_5_resolve_returns_both_fields_flagged_and_the_choice_with_its_values() {
    let scenario = Scenario::full().await;
    let store = &scenario.store;

    let reply = store
        .call("forms.resolve", json!({"text": "recipient account number"}))
        .await;
    assert_eq!(reply["ambiguous"], true, "{reply}");
    let hits = field_hits(&reply);
    assert_eq!(hits.len(), 2, "{reply}");
    for (hit, (name, form)) in hits.iter().zip([
        ("recipient bank account number", A_KEY),
        ("recipient brokerage account number", B_KEY),
    ]) {
        assert_eq!(hit["name"], name, "{reply}");
        assert_eq!(hit["ambiguous"], true, "{reply}");
        assert_eq!(hit["via"], "recipient account number", "{reply}");
        let forms = texts(&hit["forms"], "form");
        assert_eq!(
            forms,
            [form],
            "each field names the form that prints the wording: {reply}"
        );
        assert_eq!(hit["forms"][0]["item"], "Recipient account number");
    }

    let again = store
        .call("forms.resolve", json!({"text": "recipient account number"}))
        .await;
    assert_eq!(again, reply, "same graph, same answer");

    let fee = store
        .call("forms.resolve", json!({"text": "fee paid by"}))
        .await;
    assert_eq!(fee["ambiguous"], false, "{fee}");
    let hits = field_hits(&fee);
    assert_eq!(hits.len(), 1, "{fee}");
    assert_eq!(hits[0]["name"], "fee paid by");
    assert_eq!(hits[0]["value_type"], "choice");
    assert_eq!(
        texts(&hits[0]["values"], "name"),
        ["sender", "recipient", "shared"],
        "{fee}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn case_6_a_printed_rule_whose_premise_holds_and_whose_section_is_empty() {
    let scenario = Scenario::full().await;
    let store = &scenario.store;

    let reply = store
        .call(
            "forms.check",
            json!({"forms": [B], "answers": {"transfer": "some assets"}}),
        )
        .await;
    let findings = reply["findings"].as_array().expect("findings");
    assert_eq!(findings.len(), 1, "{reply}");
    assert_eq!(findings[0]["kind"], "rule_unmet", "{reply}");
    assert_eq!(findings[0]["rule"], RULE, "{reply}");
    assert_eq!(findings[0]["page"], 2, "{reply}");
    assert_eq!(findings[0]["form"]["form_id"], B, "{reply}");
    assert_eq!(findings[0]["unmet"][0]["name"], "Section 3", "{reply}");
    assert_eq!(reply["unresolved_answers"], json!([]), "{reply}");

    let filled = store
        .call(
            "forms.check",
            json!({"forms": [B], "answers": {"transfer": "some assets", "assets to transfer": "100 shares"}}),
        )
        .await;
    assert_eq!(filled["findings"], json!([]), "Section 3 filled: {filled}");
    let all = store
        .call(
            "forms.check",
            json!({"forms": [B], "answers": {"transfer": "all assets"}}),
        )
        .await;
    assert_eq!(all["findings"], json!([]), "premise does not hold: {all}");
    let outside = store
        .call(
            "forms.check",
            json!({"forms": [B], "answers": {"transfer": "half"}}),
        )
        .await;
    assert_eq!(
        outside["findings"][0]["kind"], "value_outside_domain",
        "{outside}"
    );
    let both = store
        .call(
            "forms.check",
            json!({"forms": [A], "answers": {"fee paid by": ["sender", "shared"]}}),
        )
        .await;
    assert_eq!(both["findings"][0]["kind"], "exclusive_values", "{both}");
}

#[tokio::test(flavor = "multi_thread")]
async fn case_7_two_competing_forms_in_one_set() {
    let scenario = Scenario::full().await;
    let store = &scenario.store;

    let reply = store.call("forms.check", json!({"forms": [A, C]})).await;
    let findings = reply["findings"].as_array().expect("findings");
    assert_eq!(findings.len(), 1, "{reply}");
    assert_eq!(findings[0]["kind"], "competing_forms", "{reply}");
    let mut ids = texts(&findings[0]["forms"], "form_id");
    ids.sort();
    assert_eq!(ids, [A, C], "{reply}");

    let alone = store.call("forms.check", json!({"forms": [A]})).await;
    assert_eq!(alone["findings"], json!([]), "{alone}");
}

#[tokio::test(flavor = "multi_thread")]
async fn item_descriptions_keep_the_printed_words() {
    let store = Store::new();
    let words = "  Enter the name\nexactly as printed.  ";
    let mut document = form_a();
    document["items"][0]["description"] = json!(words);
    document["items"][1]["description"] = json!("");
    document["items"][2]["description"] = Value::Null;
    let loaded = store
        .call("forms.load", json!({"document": document}))
        .await;

    let added = store
        .call(
            "forms.add_item",
            json!({
                "form": A,
                "item": {"label": "Another name", "page": 2, "order": 8,
                    "item_kind": "text", "filled_by": "customer", "description": " \n "},
                "same_as": "sender name"
            }),
        )
        .await;
    let around = store.call("forms.neighbourhood", json!({"node": A})).await;
    let outline = around["outline"].as_array().expect("outline");
    assert_eq!(outline[0]["description"], words, "{around}");
    assert_eq!(outline[1]["description"], "", "{around}");
    assert!(outline[2].get("description").is_none(), "{around}");
    assert!(outline[3].get("description").is_none(), "{around}");
    assert_eq!(outline[7]["description"], " \n ", "{around}");

    let item = store
        .call(
            "forms.neighbourhood",
            json!({"node": loaded["items"][0]["id"]}),
        )
        .await;
    assert_eq!(item["node"]["description"], words, "{item}");
    let item = store
        .call("forms.neighbourhood", json!({"node": added["item"]["id"]}))
        .await;
    assert_eq!(item["node"]["description"], " \n ", "{item}");
    let field = store
        .call("forms.neighbourhood", json!({"node": "sender name"}))
        .await;
    let asked_by = field["asked_by"].as_array().expect("asked_by");
    let first = asked_by
        .iter()
        .find(|row| row["item"] == "Sender name")
        .expect("item");
    assert_eq!(first["description"], words, "{field}");
    let second = asked_by
        .iter()
        .find(|row| row["item"] == "Another name")
        .expect("item");
    assert_eq!(second["description"], " \n ", "{field}");

    let exported = store.call("forms.export", json!({})).await;
    let nodes = exported["nodes"].as_array().expect("nodes");
    for (name, description) in [
        ("Sender name", json!(words)),
        ("Sender account number", json!("")),
        ("Recipient name", Value::Null),
        ("Another name", json!(" \n ")),
    ] {
        let node = nodes
            .iter()
            .find(|node| node["type"] == "form_item" && node["name"] == name)
            .expect("item");
        assert_eq!(node["description"], description, "{node}");
    }
    let empty = Store::new();
    empty
        .call("forms.replay", json!({"document": exported.clone()}))
        .await;
    assert_eq!(empty.call("forms.export", json!({})).await, exported);
    let replayed = empty.call("forms.neighbourhood", json!({"node": A})).await;
    assert_eq!(replayed["outline"][0]["description"], words, "{replayed}");
    assert_eq!(replayed["outline"][1]["description"], "", "{replayed}");
    assert!(
        replayed["outline"][2].get("description").is_none(),
        "{replayed}"
    );
    assert_eq!(replayed["outline"][7]["description"], " \n ", "{replayed}");
}

#[tokio::test(flavor = "multi_thread")]
async fn item_description_must_be_text() {
    let store = Store::new();
    let mut document = form_a();
    document["items"][0]["description"] = json!({"text": "Name"});
    let refused = store
        .refused("forms.load", json!({"document": document}))
        .await;
    assert!(
        refused.contains("description must be a string"),
        "{refused}"
    );
    store
        .call("forms.load", json!({"document": form_a()}))
        .await;
    let before = store.call("forms.export", json!({})).await;
    let refused = store
        .refused(
            "forms.add_item",
            json!({
                "form": A,
                "item": {"label": "Another name", "page": 2, "order": 8,
                    "item_kind": "text", "filled_by": "customer", "description": 123},
                "same_as": "sender name"
            }),
        )
        .await;
    assert!(
        refused.contains("description must be a string"),
        "{refused}"
    );
    assert_eq!(store.call("forms.export", json!({})).await, before);

    let mut document = before;
    let item = document["nodes"]
        .as_array_mut()
        .expect("nodes")
        .iter_mut()
        .find(|node| node["type"] == "form_item")
        .expect("item");
    item["description"] = json!(123);
    let empty = Store::new();
    let before = empty.call("forms.export", json!({})).await;
    let refused = empty
        .refused("forms.replay", json!({"document": document}))
        .await;
    assert!(
        refused.contains("description must be a string"),
        "{refused}"
    );
    assert_eq!(empty.call("forms.export", json!({})).await, before);
}

#[tokio::test(flavor = "multi_thread")]
async fn case_8_export_then_replay_into_an_empty_namespace_is_identical() {
    let scenario = Scenario::full().await;
    let exported = scenario.store.call("forms.export", json!({})).await;
    assert_eq!(exported["warnings"], json!([]), "{exported}");
    assert_eq!(
        exported["log"].as_array().expect("log").len(),
        2,
        "the split and the same decision: {exported}"
    );

    let empty = Store::new();
    let replayed = empty
        .call("forms.replay", json!({"document": exported.clone()}))
        .await;
    assert_eq!(replayed["replayed"], true, "{replayed}");
    let holder = empty
        .call(
            "get",
            json!({"kind": "concept", "key": "forms/form/WIRE-1@2026-01"}),
        )
        .await;
    assert_eq!(holder["entity_type"], "form");
    assert_eq!(holder["properties"]["form_id"], A);
    assert_eq!(holder["properties"]["revision"], "2026-01");
    let again = empty.call("forms.export", json!({})).await;
    assert_eq!(
        again["nodes"], exported["nodes"],
        "identical nodes and aliases"
    );
    assert_eq!(again["edges"], exported["edges"], "identical edges");
    assert_eq!(again["log"], exported["log"], "identical decision log");

    let resolved = empty
        .call("forms.resolve", json!({"text": "recipient account number"}))
        .await;
    assert_eq!(resolved["ambiguous"], true, "{resolved}");

    let refused = scenario
        .store
        .refused("forms.replay", json!({"document": exported}))
        .await;
    assert!(refused.contains("already present"), "{refused}");
}

fn replace_replay_edge_endpoints(document: &mut Value, original: &str, replacement: &str) {
    for edge in document["edges"].as_array_mut().expect("export edges") {
        for endpoint in ["source", "target"] {
            if edge[endpoint].as_str() == Some(original) {
                edge[endpoint] = json!(replacement);
            }
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn replay_refuses_mismatched_node_keys_before_writing() {
    let source = Scenario::loaded().await;
    let original = source.store.call("forms.export", json!({})).await;
    let target = Store::new();
    let before = target.call("forms.export", json!({})).await;

    for (node_type, mislabeled_key) in [
        ("field", "field:unrelated"),
        ("field_value", "field:unrelated/value:unrelated"),
    ] {
        let mut changed = original.clone();
        let node = changed["nodes"]
            .as_array_mut()
            .expect("export nodes")
            .iter_mut()
            .find(|node| node["type"] == node_type)
            .expect("export includes the node type");
        let canonical = node["key"].as_str().expect("content key").to_owned();
        let name = node["name"].as_str().expect("node name").to_owned();
        node["key"] = json!(mislabeled_key);
        replace_replay_edge_endpoints(&mut changed, &canonical, mislabeled_key);

        let refused = target
            .refused("forms.replay", json!({"document": changed}))
            .await;
        for part in [
            "replay_key_mismatch".to_owned(),
            format!("{name:?}"),
            format!("{mislabeled_key:?}"),
            format!("{canonical:?}"),
        ] {
            assert!(refused.contains(part.as_str()), "{refused}");
        }
        assert_eq!(target.call("forms.export", json!({})).await, before);
    }

    let replayed = target
        .call("forms.replay", json!({"document": original.clone()}))
        .await;
    assert_eq!(replayed["replayed"], true, "{replayed}");
    assert_eq!(target.call("forms.export", json!({})).await, original);
}

#[tokio::test(flavor = "multi_thread")]
async fn replay_accepts_the_content_key_of_the_staged_item_order() {
    let source = Scenario::loaded().await;
    let mut document = source.store.call("forms.export", json!({})).await;
    let item = document["nodes"]
        .as_array_mut()
        .expect("export nodes")
        .iter_mut()
        .find(|node| node["type"] == "form_item")
        .expect("export includes an item");
    let original = item["key"].as_str().expect("item key").to_owned();
    let (form, order_label) = original.split_once("/item:").expect("item key kind");
    let (_, label) = order_label.split_once(':').expect("item key label");
    let order = u64::MAX;
    let staged_order = json!(order as f64);
    let canonical = format!("{form}/item:{staged_order}:{label}");
    item["key"] = json!(canonical);
    item["properties"]["order"] = json!(order);
    replace_replay_edge_endpoints(&mut document, &original, &canonical);

    let target = Store::new();
    let replayed = target
        .call("forms.replay", json!({"document": document}))
        .await;
    assert_eq!(replayed["replayed"], true, "{replayed}");
    let exported = target.call("forms.export", json!({})).await;
    let replayed_item = exported["nodes"]
        .as_array()
        .expect("export nodes")
        .iter()
        .find(|node| node["key"].as_str() == Some(canonical.as_str()))
        .expect("replay preserves the staged key");
    assert_eq!(replayed_item["properties"]["order"], staged_order);
}

#[tokio::test(flavor = "multi_thread")]
async fn case_9_depends_on_from_an_item_to_a_form_is_refused_with_the_allowed_pairs() {
    let scenario = Scenario::loaded().await;
    let store = &scenario.store;
    let item = scenario.loaded_b["items"][0]["id"].clone();
    let form = scenario.loaded_a["form"]["id"].clone();

    let message = store
        .refused(
            "link",
            json!({"source_id": item, "target_id": form, "relation": "depends_on"}),
        )
        .await;
    assert!(
        message.contains("allowed pairs for depends_on"),
        "{message}"
    );
    for pair in [
        "concept:form -> concept:form",
        "concept:form_rule -> concept:field",
        "concept:form_rule -> concept:field_value",
    ] {
        assert!(message.contains(pair), "missing {pair}: {message}");
    }
    assert!(
        !message.contains("concept:form_item -> concept:form"),
        "{message}"
    );

    let b_form = scenario.loaded_b["form"]["id"].clone();
    store
        .call(
            "link",
            json!({"source_id": b_form, "target_id": form, "relation": "depends_on"}),
        )
        .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_refused_write_leaves_nothing_behind() {
    let scenario = Scenario::loaded().await;
    let store = &scenario.store;
    let before = store.call("forms.export", json!({})).await;

    let mut broken = form_c();
    broken["items"][0]["field"] = json!("no such field");
    let message = store
        .refused("forms.load", json!({"document": broken}))
        .await;
    assert!(message.contains("no such field"), "{message}");

    let refused = store
        .refused(
            "forms.split",
            json!({
                "field": "sender name",
                "item": scenario.loaded_a["items"][1]["id"],
                "existing_name": "one",
                "new_name": "two",
                "new_definition": "Two."
            }),
        )
        .await;
    assert!(refused.contains("already means"), "{refused}");

    let after = store.call("forms.export", json!({})).await;
    assert_eq!(after, before);
}

const ACCT: &str = "ACCT-1";
const JOINT_RULE: &str = "Give the account type when a joint holder is named";
const CERT: &str = "CERT-1";
const CERT_RULE: &str = "A certificate number is given for common shares";

/// A form whose two rules hang on a choice field: one takes the choice as its
/// premise, the other requires the choice's item.
fn form_d() -> Value {
    json!({
        "form_id": ACCT,
        "revision": "2026-04",
        "title": "Account opening",
        "source": {"url": "https://forms.example/acct-1.pdf", "sha256": "4".repeat(64)},
        "fields": [
            {
                "name": "account type",
                "definition": "Who owns the account.",
                "value_type": "choice",
                "exclusive": true,
                "values": [
                    {"name": "individual", "definition": "One owner."},
                    {"name": "joint", "definition": "Two owners."}
                ]
            },
            {"name": "joint holder name", "definition": "Full legal name of the second owner.", "value_type": "text"}
        ],
        "items": [
            item("Account type", 1, 1, "choice", "account type"),
            item("Joint holder name", 1, 2, "text", "joint holder name")
        ],
        "rules": [
            {
                "text": "Name the joint holder once the account type is given",
                "page": 1,
                "depends_on": [{"field": "account type"}],
                "enables": [{"item": "Joint holder name"}]
            },
            {
                "text": JOINT_RULE,
                "page": 1,
                "depends_on": [{"field": "joint holder name"}],
                "enables": [{"item": "Account type"}]
            }
        ]
    })
}

/// A form whose field "amount" means something other than A's "amount", with a
/// rule that takes it as a premise.
fn form_e() -> Value {
    json!({
        "form_id": CERT,
        "revision": "2026-05",
        "title": "Share certificate request",
        "source": {"url": "https://forms.example/cert-1.pdf", "sha256": "5".repeat(64)},
        "fields": [
            {"name": "amount", "definition": "Number of shares on the certificate.", "value_type": "amount"},
            {
                "name": "share class",
                "definition": "Class of the shares.",
                "value_type": "choice",
                "exclusive": true,
                "values": [
                    {"name": "common", "definition": "Common shares."},
                    {"name": "preferred", "definition": "Preferred shares."}
                ]
            },
            {"name": "certificate number", "definition": "Number printed on the certificate.", "value_type": "identifier"}
        ],
        "items": [
            item("Number of shares", 1, 1, "text", "amount"),
            item("Share class", 1, 2, "choice", "share class"),
            item("Certificate number", 1, 3, "text", "certificate number")
        ],
        "rules": [
            {
                "text": CERT_RULE,
                "page": 1,
                "depends_on": [{"field": "amount"}, {"field": "share class", "value": "common"}],
                "enables": [{"item": "Certificate number"}]
            }
        ]
    })
}

fn kinds(reply: &Value) -> Vec<String> {
    texts(&reply["findings"], "kind")
}

fn node_of<'a>(export: &'a Value, node_type: &str, name: &str) -> &'a Value {
    export["nodes"]
        .as_array()
        .expect("nodes")
        .iter()
        .find(|n| n["type"] == node_type && n["name"] == name)
        .unwrap_or_else(|| panic!("no {node_type} named {name}: {export}"))
}

#[tokio::test(flavor = "multi_thread")]
async fn a_choice_answer_outside_its_values_answers_nothing() {
    let store = Store::new();
    store
        .call("forms.load", json!({"document": form_d()}))
        .await;

    let outside = store
        .call(
            "forms.check",
            json!({"forms": [ACCT], "answers": {"account type": "corporate"}}),
        )
        .await;
    assert_eq!(
        kinds(&outside),
        ["value_outside_domain"],
        "an answer outside the values holds no premise: {outside}"
    );

    let required = store
        .call(
            "forms.check",
            json!({"forms": [ACCT], "answers": {"account type": "corporate", "joint holder name": "Pat Doe"}}),
        )
        .await;
    // The joint holder line is asked only once an account type is given, so
    // while the type is outside its values the joint holder's answer fills a
    // line that is not asked and holds no premise of its own rule.
    assert_eq!(
        kinds(&required),
        ["value_outside_domain"],
        "an answer outside the values brings no line into play: {required}"
    );
    let not_asked = required["answers_not_asked"]
        .as_array()
        .expect("answers_not_asked");
    assert_eq!(not_asked.len(), 1, "{required}");
    assert_eq!(not_asked[0]["field"], "joint holder name", "{required}");
    assert_eq!(required["consistent"], false, "{required}");

    let within = store
        .call(
            "forms.check",
            json!({"forms": [ACCT], "answers": {"account type": "joint", "joint holder name": "Pat Doe"}}),
        )
        .await;
    assert_eq!(within["findings"], json!([]), "{within}");
    assert_eq!(within["consistent"], true, "{within}");
}

#[tokio::test(flavor = "multi_thread")]
async fn an_answer_that_names_no_field_leaves_the_set_unconfirmed() {
    let scenario = Scenario::loaded().await;
    let store = &scenario.store;
    let reply = store
        .call(
            "forms.check",
            json!({"forms": [B], "answers": {"no such field": "x"}}),
        )
        .await;
    assert_eq!(reply["findings"], json!([]), "{reply}");
    assert_eq!(
        reply["unresolved_answers"]
            .as_array()
            .expect("unresolved_answers")
            .len(),
        1,
        "{reply}"
    );
    assert_eq!(
        reply["consistent"], false,
        "an answer that was never checked confirms nothing: {reply}"
    );

    let checked = store
        .call(
            "forms.check",
            json!({"forms": [B], "answers": {"transfer": "all assets"}}),
        )
        .await;
    assert_eq!(checked["consistent"], true, "{checked}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_rule_on_an_undecided_field_is_not_checked_until_the_field_is_decided() {
    let store = Store::new();
    store
        .call("forms.load", json!({"document": form_a()}))
        .await;
    let loaded = store
        .call("forms.load", json!({"document": form_e()}))
        .await;
    let shares = loaded["items"]
        .as_array()
        .expect("items")
        .iter()
        .find(|i| i["label"] == "Number of shares")
        .expect("the item asking for amount");
    assert_eq!(
        shares["field"],
        Value::Null,
        "amount names another meaning: {loaded}"
    );

    let common = json!({"forms": [CERT], "answers": {"share class": "common"}});
    let waiting = store.call("forms.check", common.clone()).await;
    assert_eq!(
        waiting["findings"],
        json!([]),
        "the rule's other premise alone is not the rule: {waiting}"
    );
    let unchecked = waiting["rules_unchecked"]
        .as_array()
        .expect("rules_unchecked");
    assert_eq!(unchecked.len(), 1, "{waiting}");
    assert_eq!(unchecked[0]["rule"], CERT_RULE, "{waiting}");
    assert_eq!(unchecked[0]["pending"], json!(["amount"]), "{waiting}");
    assert_eq!(waiting["consistent"], false, "{waiting}");

    let exported = store.call("forms.export", json!({})).await;
    let replayed = Store::new();
    replayed
        .call("forms.replay", json!({"document": exported}))
        .await;
    let after_replay = replayed.call("forms.check", common.clone()).await;
    let replayed_unchecked = after_replay["rules_unchecked"]
        .as_array()
        .expect("rules_unchecked");
    assert_eq!(
        replayed_unchecked.len(),
        1,
        "the mark survives export and replay: {after_replay}"
    );
    assert_eq!(replayed_unchecked[0]["rule"], CERT_RULE, "{after_replay}");
    assert_eq!(
        replayed_unchecked[0]["pending"],
        json!(["amount"]),
        "{after_replay}"
    );

    let decided = store
        .call(
            "forms.same",
            json!({
                "item": shares["id"],
                "new_field": {"name": "share count", "definition": "Number of shares on the certificate.", "value_type": "amount"}
            }),
        )
        .await;
    assert_eq!(decided["rules_settled"], json!([CERT_RULE]), "{decided}");

    let settled = store.call("forms.check", common).await;
    assert_eq!(settled["findings"], json!([]), "{settled}");
    assert_eq!(settled["rules_unchecked"], json!([]), "{settled}");
    assert_eq!(settled["consistent"], true, "{settled}");

    let holds = store
        .call(
            "forms.check",
            json!({"forms": [CERT], "answers": {"share class": "common", "share count": "10"}}),
        )
        .await;
    assert_eq!(kinds(&holds), ["rule_unmet"], "{holds}");
    assert_eq!(holds["findings"][0]["rule"], CERT_RULE, "{holds}");
    assert_eq!(
        holds["findings"][0]["unmet"][0]["name"], "Certificate number",
        "{holds}"
    );

    let export = store.call("forms.export", json!({})).await;
    let rule = node_of(&export, "form_rule", CERT_RULE);
    assert!(
        rule["properties"].get("premises_pending").is_none(),
        "{rule}"
    );
    let item = node_of(&export, "form_item", "Number of shares");
    assert!(item["properties"].get("field_pending").is_none(), "{item}");
}

#[tokio::test(flavor = "multi_thread")]
async fn split_keeps_a_loaded_items_alias_separate_from_its_pending_rule_wording() {
    let store = Store::new();
    let mut wire = form_a();
    let mut certificate = form_e();
    for document in [&mut wire, &mut certificate] {
        let amount = document["fields"]
            .as_array_mut()
            .expect("fields")
            .iter_mut()
            .find(|f| f["name"] == "amount")
            .expect("amount field");
        amount["aliases"] = json!(["total"]);
    }
    certificate["items"][0]["field"] = json!("total");
    store.call("forms.load", json!({"document": wire})).await;
    let loaded = store
        .call("forms.load", json!({"document": certificate}))
        .await;
    let item = &loaded["items"][0];
    assert_eq!(item["label"], "Number of shares", "{loaded}");
    assert_eq!(item["field"], Value::Null, "{item}");
    let split = store
        .call(
            "forms.split",
            json!({
                "field": "amount", "item": item["id"], "existing_name": "transfer amount",
                "new_name": "share count", "new_definition": "Number of shares on the certificate."
            }),
        )
        .await;
    assert_eq!(split["general"]["name"], "total", "{split}");
    assert_eq!(split["rules_settled"], json!([CERT_RULE]), "{split}");
    assert_eq!(split["item"]["id"], item["id"], "{split}");
}

fn branch_document(values: usize, exclusive: bool) -> Value {
    let values: Vec<Value> = (1..=values)
        .map(
            |n| json!({"name": format!("branch {n}"), "definition": format!("Branch number {n}.")}),
        )
        .collect();
    json!({
        "form_id": if exclusive { "HOME-1" } else { "VISIT-1" },
        "revision": format!("2026-{:02}", values.len()),
        "title": "Branch choice",
        "source": {"url": "https://forms.example/branch.pdf", "sha256": "6".repeat(64)},
        "fields": [{
            "name": if exclusive { "home branch" } else { "visited branches" },
            "definition": "The branch the account is held at.",
            "value_type": "choice",
            "exclusive": exclusive,
            "values": values
        }],
        "items": [item("Branch", 1, 1, "choice", if exclusive { "home branch" } else { "visited branches" })]
    })
}

#[tokio::test(flavor = "multi_thread")]
async fn an_exclusive_field_with_more_values_than_the_cap_is_refused() {
    let store = Store::new();
    let message = store
        .refused("forms.load", json!({"document": branch_document(49, true)}))
        .await;
    assert!(message.contains("at most 48"), "{message}");
    assert!(message.contains("home branch"), "{message}");

    let at_cap = store
        .call("forms.load", json!({"document": branch_document(48, true)}))
        .await;
    assert_eq!(at_cap["loaded"], true, "{at_cap}");
    let open = store
        .call(
            "forms.load",
            json!({"document": branch_document(49, false)}),
        )
        .await;
    assert_eq!(
        open["loaded"], true,
        "the cap binds exclusive fields only: {open}"
    );
}

/// A form whose key reads `form:BRANCH-48@exclusive` loads, reads, exports and replays: no
/// part of the store takes its key or its items' keys for a secret.
#[tokio::test(flavor = "multi_thread")]
async fn a_form_keyed_branch_48_at_exclusive_loads_and_replays() {
    let store = Store::new();
    let mut document = branch_document(2, true);
    document["form_id"] = json!("BRANCH-48");
    document["revision"] = json!("exclusive");
    let loaded = store
        .call("forms.load", json!({"document": document}))
        .await;
    assert_eq!(loaded["loaded"], true, "{loaded}");
    let read = store
        .call(
            "forms.neighbourhood",
            json!({"node": "BRANCH-48@exclusive"}),
        )
        .await;
    assert!(
        read.to_string().contains("form:BRANCH-48@exclusive"),
        "{read}"
    );
    let exported = store.call("forms.export", json!({})).await;
    assert!(
        exported
            .to_string()
            .contains("\"form:BRANCH-48@exclusive\""),
        "{exported}"
    );
    let empty = Store::new();
    empty
        .call("forms.replay", json!({"document": exported.clone()}))
        .await;
    assert_eq!(empty.call("forms.export", json!({})).await, exported);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_reused_exclusive_field_links_its_new_values_to_the_old() {
    let store = Store::new();
    store
        .call("forms.load", json!({"document": form_a()}))
        .await;
    let recall = json!({
        "form_id": "WIRE-3",
        "revision": "2026-06",
        "title": "Wire recall",
        "source": {"url": "https://forms.example/wire-3.pdf", "sha256": "7".repeat(64)},
        "fields": [{
            "name": "fee paid by",
            "definition": "Who pays the transfer fees.",
            "value_type": "choice",
            "exclusive": true,
            "values": [
                {"name": "sender", "definition": "The sender pays every fee."},
                {"name": "waived", "definition": "No fee is charged."},
                {"name": "split evenly", "definition": "Each side pays half of every fee."}
            ]
        }],
        "items": [item("Fee paid by", 1, 1, "choice", "fee paid by")]
    });
    let loaded = store.call("forms.load", json!({"document": recall})).await;
    assert_eq!(loaded["counts"]["fields_reused"], 1, "{loaded}");
    assert_eq!(loaded["counts"]["values"], 2, "{loaded}");

    for pair in [
        ["sender", "waived"],
        ["waived", "split evenly"],
        ["shared", "split evenly"],
    ] {
        let reply = store
            .call(
                "forms.check",
                json!({"forms": ["WIRE-3"], "answers": {"fee paid by": pair}}),
            )
            .await;
        assert_eq!(kinds(&reply), ["exclusive_values"], "{pair:?}: {reply}");
    }
}

fn sectioned(label: &str, page: u32, order: u32, section: &str, field: &str) -> Value {
    let mut entry = item(label, page, order, "text", field);
    entry["section"] = json!(section);
    entry
}

#[tokio::test(flavor = "multi_thread")]
async fn a_section_is_filled_only_when_every_item_in_it_is_answered() {
    let store = Store::new();
    store
        .call(
            "forms.load",
            json!({"document": {
                "form_id": "PART-1",
                "revision": "2026-07",
                "title": "Applicant details",
                "source": {"url": "https://forms.example/part-1.pdf", "sha256": "8".repeat(64)},
                "fields": [
                    {
                        "name": "applicant type",
                        "definition": "Whether a person or a company applies.",
                        "value_type": "choice",
                        "exclusive": true,
                        "values": [
                            {"name": "person", "definition": "A natural person."},
                            {"name": "company", "definition": "A registered company."}
                        ]
                    },
                    {"name": "company name", "definition": "Registered name of the company.", "value_type": "text"},
                    {"name": "company number", "definition": "Registration number of the company.", "value_type": "identifier"}
                ],
                "sections": [{"label": "Company details", "order": 2}],
                "items": [
                    item("Applicant type", 1, 1, "choice", "applicant type"),
                    sectioned("Company name", 1, 2, "Company details", "company name"),
                    sectioned("Company number", 1, 3, "Company details", "company number")
                ],
                "rules": [{
                    "text": "If a company applies, complete Company details",
                    "page": 1,
                    "depends_on": [{"field": "applicant type", "value": "company"}],
                    "enables": [{"section": "Company details"}]
                }]
            }}),
        )
        .await;

    let partial = store
        .call(
            "forms.check",
            json!({"forms": ["PART-1"], "answers": {"applicant type": "company", "company name": "Acme"}}),
        )
        .await;
    assert_eq!(
        kinds(&partial),
        ["rule_unmet"],
        "one answered item of two does not fill the section: {partial}"
    );
    assert_eq!(partial["consistent"], false, "{partial}");

    let full = store
        .call(
            "forms.check",
            json!({"forms": ["PART-1"], "answers": {"applicant type": "company", "company name": "Acme", "company number": "12345"}}),
        )
        .await;
    assert_eq!(full["findings"], json!([]), "{full}");
    assert_eq!(full["consistent"], true, "{full}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_section_sorts_at_the_first_page_of_what_it_contains() {
    let store = Store::new();
    store
        .call(
            "forms.load",
            json!({"document": {
                "form_id": "MIX-1",
                "revision": "2026-07",
                "title": "Contact sheet",
                "source": {"url": "https://forms.example/mix-1.pdf", "sha256": "9".repeat(64)},
                "fields": [
                    {"name": "contact name", "definition": "Name of the person to contact.", "value_type": "text"},
                    {"name": "reference", "definition": "Reference printed on the letter.", "value_type": "identifier"},
                    {"name": "postal address", "definition": "Where to send the letter.", "value_type": "text"}
                ],
                "sections": [{"label": "Contact", "order": 1, "sections": [{"label": "Address", "order": 2}]}],
                "items": [
                    sectioned("Contact name", 1, 1, "Contact", "contact name"),
                    sectioned("Postal address", 2, 1, "Address", "postal address"),
                    item("Reference", 1, 2, "text", "reference")
                ]
            }}),
        )
        .await;
    let around = store
        .call("forms.neighbourhood", json!({"node": "MIX-1"}))
        .await;
    let outline = around["outline"].as_array().expect("outline");
    assert_eq!(outline.len(), 2, "{around}");
    assert_eq!(outline[0]["section"], "Contact", "{around}");
    let contact = outline[0]["contents"].as_array().expect("contact contents");
    assert_eq!(contact.len(), 2, "{around}");
    assert_eq!(contact[0]["label"], "Contact name", "{around}");
    assert_eq!(contact[1]["section"], "Address", "{around}");
    assert_eq!(
        contact[1]["contents"][0]["label"], "Postal address",
        "{around}"
    );
    assert_eq!(outline[1]["label"], "Reference", "{around}");
}

#[tokio::test(flavor = "multi_thread")]
async fn an_outline_expands_a_shared_section_once_and_refuses_a_cycle() {
    let store = Store::new();
    let loaded = store
        .call(
            "forms.load",
            json!({"document": {
                "form_id": "NEST-1",
                "revision": "2026-07",
                "title": "Nested contact sheet",
                "source": {"url": "https://forms.example/nest-1.pdf", "sha256": "8".repeat(64)},
                "fields": [
                    {"name": "contact name", "definition": "Name of the person to contact.", "value_type": "text"},
                    {"name": "postal address", "definition": "Where to send the letter.", "value_type": "text"}
                ],
                "sections": [{"label": "Contact", "order": 1, "sections": [{"label": "Address", "order": 2}]}],
                "items": [
                    sectioned("Contact name", 1, 1, "Contact", "contact name"),
                    sectioned("Postal address", 2, 1, "Address", "postal address")
                ]
            }}),
        )
        .await;
    let form = loaded["form"]["id"].clone();
    let around = store
        .call("forms.neighbourhood", json!({"node": "NEST-1"}))
        .await;
    let contact = around["outline"][0].clone();
    assert_eq!(contact["section"], "Contact", "{around}");
    let address = contact["contents"][1].clone();
    assert_eq!(address["section"], "Address", "{around}");

    // A section under two parents is expanded at its first appearance in printed order
    // and named again at the later one with repeat and no contents.
    store
        .call(
            "link",
            json!({"source_id": form, "target_id": address["id"], "relation": "contains"}),
        )
        .await;
    let around = store
        .call("forms.neighbourhood", json!({"node": "NEST-1"}))
        .await;
    let outline = around["outline"].as_array().expect("outline");
    assert_eq!(outline.len(), 2, "{around}");
    let first = &outline[0]["contents"][1];
    assert_eq!(first["id"], address["id"], "{around}");
    assert_eq!(first["contents"][0]["label"], "Postal address", "{around}");
    assert!(first.get("repeat").is_none(), "{around}");
    let again = &outline[1];
    assert_eq!(again["id"], address["id"], "{around}");
    assert_eq!(again["section"], "Address", "{around}");
    assert_eq!(again["repeat"], true, "{around}");
    assert!(again.get("contents").is_none(), "{around}");

    // A section that contains one of its own ancestors is refused, naming it.
    store
        .call(
            "link",
            json!({"source_id": address["id"], "target_id": contact["id"], "relation": "contains"}),
        )
        .await;
    let refused = store
        .refused("forms.neighbourhood", json!({"node": "NEST-1"}))
        .await;
    let contact_id = contact["id"].as_str().expect("contact id");
    assert!(
        refused.contains(&format!("revisits section {contact_id}")),
        "{refused}"
    );
}

/// A chain of sections `<prefix>1` to `<prefix><depth>`, each inside the one before.
fn section_chain(prefix: &str, depth: u32) -> Value {
    let mut section = json!({"label": format!("{prefix}{depth}"), "order": depth});
    for level in (1..depth).rev() {
        section =
            json!({"label": format!("{prefix}{level}"), "order": level, "sections": [section]});
    }
    section
}

/// Every section view in an outline, nested ones included.
fn section_views(outline: &Value) -> Vec<&Value> {
    let mut views = Vec::new();
    let mut pending: Vec<&Value> = outline.as_array().into_iter().flatten().collect();
    while let Some(view) = pending.pop() {
        if view.get("section").is_some() {
            views.push(view);
            pending.extend(view["contents"].as_array().into_iter().flatten());
        }
    }
    views
}

#[tokio::test(flavor = "multi_thread")]
async fn an_outline_of_shared_sections_nested_twenty_deep_stays_the_size_of_the_form() {
    const DEPTH: u32 = 20;
    let store = Store::new();
    store
        .call(
            "forms.load",
            json!({"document": {
                "form_id": "DEEP-1",
                "revision": "2026-07",
                "title": "Deeply shared sections",
                "source": {"url": "https://forms.example/deep-1.pdf", "sha256": "7".repeat(64)},
                "fields": [
                    {"name": "contact name", "definition": "Name of the person to contact.", "value_type": "text"},
                    {"name": "postal address", "definition": "Where to send the letter.", "value_type": "text"}
                ],
                "sections": [section_chain("A", DEPTH), section_chain("B", DEPTH)],
                "items": [
                    sectioned("Contact name", 1, 1, &format!("A{DEPTH}"), "contact name"),
                    sectioned("Postal address", 1, 2, &format!("B{DEPTH}"), "postal address")
                ]
            }}),
        )
        .await;
    let around = store
        .call("forms.neighbourhood", json!({"node": "DEEP-1"}))
        .await;
    let ids: std::collections::HashMap<String, Value> = section_views(&around["outline"])
        .into_iter()
        .map(|view| {
            (
                view["section"].as_str().expect("label").to_string(),
                view["id"].clone(),
            )
        })
        .collect();
    assert_eq!(ids.len(), 2 * DEPTH as usize, "{around}");

    // Both sections of each level contain both sections of the next, so the paths
    // from the form to the deepest level number 2^DEPTH.
    for level in 1..DEPTH {
        for (from, to) in [("A", "B"), ("B", "A")] {
            store
                .call(
                    "link",
                    json!({
                        "source_id": ids[&format!("{from}{level}")],
                        "target_id": ids[&format!("{to}{}", level + 1)],
                        "relation": "contains",
                    }),
                )
                .await;
        }
    }
    let around = store
        .call("forms.neighbourhood", json!({"node": "DEEP-1"}))
        .await;
    let views = section_views(&around["outline"]);
    // The two top sections, then each deeper section once under each of its two parents.
    assert_eq!(
        views.len(),
        2 + 4 * (DEPTH as usize - 1),
        "{} views",
        views.len()
    );
    let mut expanded = std::collections::HashSet::new();
    for view in &views {
        if view.get("repeat").is_some() {
            assert_eq!(view["repeat"], true, "{view}");
            assert!(view.get("contents").is_none(), "{view}");
        } else {
            assert!(
                expanded.insert(view["id"].as_str().expect("id").to_string()),
                "a section is expanded twice: {view}"
            );
        }
    }
    assert_eq!(expanded.len(), 2 * DEPTH as usize, "{around}");
}

fn payment_form() -> Value {
    let mut by_cheque = item("By cheque", 1, 2, "choice", "payment method");
    by_cheque["value"] = json!("cheque");
    json!({
        "form_id": "PAY-1",
        "revision": "2026-08",
        "title": "Payment instruction",
        "source": {"url": "https://forms.example/pay-1.pdf", "sha256": "a".repeat(64)},
        "fields": [
            {
                "name": "payment method",
                "definition": "How the payment is made.",
                "value_type": "choice",
                "exclusive": true,
                "values": [
                    {"name": "cheque", "definition": "A paper cheque."},
                    {"name": "card", "definition": "A payment card."}
                ]
            },
            {"name": "card number", "definition": "Number printed on the payment card.", "value_type": "identifier", "aliases": ["card no"]}
        ],
        "items": [
            item("Card", 1, 1, "text", "card number"),
            by_cheque,
            item("Payment method", 1, 3, "choice", "payment method")
        ]
    })
}

#[tokio::test(flavor = "multi_thread")]
async fn added_option_keeps_its_value_in_the_view_and_export() {
    let store = Store::new();
    store
        .call("forms.load", json!({"document": payment_form()}))
        .await;
    let added = store
        .call(
            "forms.add_item",
            json!({
                "form": "PAY-1",
                "item": {"label": "By card", "page": 1, "order": 4, "item_kind": "choice", "filled_by": "customer"},
                "value": {"field": "Payment Method", "value": "CARD"}
            }),
        )
        .await;
    let no_value = store
        .call(
            "forms.add_item",
            json!({
                "form": "PAY-1",
                "item": {"label": "Payment choice", "page": 1, "order": 5, "item_kind": "choice", "filled_by": "customer"},
                "same_as": "payment method"
            }),
        )
        .await;
    assert_eq!(no_value["status"], "same", "{no_value}");

    let view = store
        .call("forms.neighbourhood", json!({"node": "PAY-1"}))
        .await;
    let outline = view["outline"].as_array().expect("outline");
    let option = outline
        .iter()
        .find(|entry| entry["id"] == added["item"]["id"])
        .expect("added option");
    assert_eq!(option["value"], "card", "{view}");
    let field_item = outline
        .iter()
        .find(|entry| entry["id"] == no_value["item"]["id"])
        .expect("added field item");
    assert_eq!(field_item["field"], "payment method", "{view}");
    assert!(field_item.get("value").is_none(), "{view}");

    let export = store.call("forms.export", json!({})).await;
    let key = export["nodes"]
        .as_array()
        .expect("nodes")
        .iter()
        .find(|node| node["type"] == "form_item" && node["name"] == "By card")
        .expect("added item")["key"]
        .clone();
    assert!(
        export["edges"]
            .as_array()
            .expect("edges")
            .iter()
            .any(|edge| {
                edge["source"] == key
                    && edge["relation"] == "variant_of"
                    && edge["target"] == "field:payment method/value:card"
            }),
        "{export}"
    );
    let restored = Store::new();
    restored
        .call("forms.replay", json!({"document": export}))
        .await;
    let restored_view = restored
        .call("forms.neighbourhood", json!({"node": "PAY-1"}))
        .await;
    assert!(
        restored_view["outline"]
            .as_array()
            .expect("outline")
            .iter()
            .any(|entry| { entry["label"] == "By card" && entry["value"] == "card" }),
        "{restored_view}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn added_option_refuses_values_outside_its_field_and_fields_outside_its_form() {
    let store = Store::new();
    store
        .call("forms.load", json!({"document": payment_form()}))
        .await;
    store
        .call("forms.load", json!({"document": form_b()}))
        .await;
    let before = store.call("forms.export", json!({})).await;
    for binding in [
        json!({"field": "payment method", "value": "unknown"}),
        json!({"field": "payment method", "value": "some assets"}),
        json!({"field": "transfer", "value": "some assets"}),
    ] {
        store
            .refused(
                "forms.add_item",
                json!({
                    "form": "PAY-1",
                    "item": {"label": "Invalid option", "page": 1, "order": 4, "item_kind": "choice", "filled_by": "customer"},
                    "value": binding
                }),
            )
            .await;
        assert_eq!(store.call("forms.export", json!({})).await, before);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn added_option_finds_a_field_represented_only_by_another_option() {
    let mut document = payment_form();
    document["items"] = json!([document["items"][1].clone()]);
    let store = Store::new();
    store
        .call("forms.load", json!({"document": document.clone()}))
        .await;
    let added = store
        .call(
            "forms.add_item",
            json!({
                "form": "PAY-1",
                "item": {"label": "By card", "page": 1, "order": 4, "item_kind": "text", "filled_by": "customer"},
                "value": {"field": "payment method", "value": "card"}
            }),
        )
        .await;
    assert_eq!(added["status"], "bound", "{added}");
    let view = store
        .call("forms.neighbourhood", json!({"node": "PAY-1"}))
        .await;
    assert!(
        view["outline"]
            .as_array()
            .expect("outline")
            .iter()
            .any(|entry| { entry["label"] == "By card" && entry["value"] == "card" }),
        "{view}"
    );

    let mut loaded_item = item("By card", 1, 4, "text", "payment method");
    loaded_item["value"] = json!("card");
    document["items"]
        .as_array_mut()
        .expect("items")
        .push(loaded_item);
    let other = Store::new();
    let loaded = other
        .call("forms.load", json!({"document": document}))
        .await;
    let warning = "item \"By card\" has kind \"text\" but binds a choice value of field \"payment method\" with value_type \"choice\"";
    assert!(
        added["warnings"]
            .as_array()
            .expect("warnings")
            .contains(&json!(warning)),
        "{added}"
    );
    assert!(
        loaded["warnings"]
            .as_array()
            .expect("warnings")
            .contains(&json!(warning)),
        "{loaded}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn added_option_refuses_conflicting_binding_arguments_without_writing() {
    let store = Store::new();
    store
        .call("forms.load", json!({"document": payment_form()}))
        .await;
    let before = store.call("forms.export", json!({})).await;
    for extra in [
        json!({"field": {"name": "payment method", "definition": "How the payment is made.", "value_type": "choice"}}),
        json!({"same_as": "payment method"}),
    ] {
        let mut args = json!({
            "form": "PAY-1",
            "item": {"label": "Invalid option", "page": 1, "order": 4, "item_kind": "choice", "filled_by": "customer"},
            "value": {"field": "payment method", "value": "card"}
        });
        args.as_object_mut()
            .expect("arguments")
            .extend(extra.as_object().expect("extra arguments").clone());
        store.refused("forms.add_item", args).await;
        assert_eq!(store.call("forms.export", json!({})).await, before);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn resolve_orders_every_hit_by_rank_and_names_the_wording_that_matched() {
    let store = Store::new();
    store
        .call("forms.load", json!({"document": payment_form()}))
        .await;

    let card = store.call("forms.resolve", json!({"text": "card"})).await;
    let hits = card["hits"].as_array().expect("hits");
    assert_eq!(hits.len(), 2, "{card}");
    assert_eq!(
        (&hits[0]["type"], &hits[0]["name"]),
        (&json!("field_value"), &json!("card")),
        "a value named by the text outranks a field reached through a label: {card}"
    );
    assert_eq!(
        (&hits[1]["type"], &hits[1]["name"]),
        (&json!("field"), &json!("card number")),
        "{card}"
    );
    assert_eq!(hits[1]["matched_by"], "label", "{card}");
    assert_eq!(hits[1]["matched_wording"], "Card", "{card}");

    let alias = store
        .call("forms.resolve", json!({"text": "Card No"}))
        .await;
    let fields = field_hits(&alias);
    assert_eq!(fields.len(), 1, "{alias}");
    assert_eq!(fields[0]["matched_by"], "alias", "{alias}");
    assert_eq!(fields[0]["matched_wording"], "card no", "{alias}");

    let option = store
        .call("forms.resolve", json!({"text": "by cheque"}))
        .await;
    let value = option["hits"]
        .as_array()
        .expect("hits")
        .iter()
        .find(|hit| hit["type"] == "field_value")
        .unwrap_or_else(|| panic!("the option's value: {option}"));
    assert_eq!(value["name"], "cheque", "{option}");
    assert_eq!(value["matched_by"], "label", "{option}");
    assert_eq!(value["forms"][0]["item"], "By cheque", "{option}");
    assert_eq!(value["forms"][0]["form"], "form:PAY-1@2026-08", "{option}");
}

fn reference_form(form_id: &str, field: &str, definition: &str, digest: &str) -> Value {
    json!({
        "form_id": form_id,
        "revision": "2026-10",
        "title": format!("Reference sheet {form_id}"),
        "source": {"url": format!("https://forms.example/{form_id}.pdf"), "sha256": digest.repeat(64)},
        "fields": [{"name": field, "definition": definition, "value_type": "identifier"}],
        "items": [item("Ref", 1, 1, "text", field)]
    })
}

#[tokio::test(flavor = "multi_thread")]
async fn resolve_with_a_form_counts_only_the_labels_that_form_prints() {
    let store = Store::new();
    for (form_id, field, definition, digest) in [
        ("REF-A", "payee code", "Code the payee is known by.", "c"),
        ("REF-B", "claim number", "Number of the claim.", "d"),
    ] {
        store
            .call(
                "forms.load",
                json!({"document": reference_form(form_id, field, definition, digest)}),
            )
            .await;
    }

    let open = store.call("forms.resolve", json!({"text": "Ref"})).await;
    let fields = field_hits(&open);
    let mut names: Vec<&str> = fields
        .iter()
        .map(|hit| hit["name"].as_str().unwrap())
        .collect();
    names.sort_unstable();
    assert_eq!(names, ["claim number", "payee code"], "{open}");
    assert_eq!(open["ambiguous"], true, "{open}");
    assert!(fields.iter().all(|hit| hit["ambiguous"] == true), "{open}");
    assert!(open.get("form").is_none(), "{open}");

    for (form, form_id, field) in [
        ("REF-A", "REF-A", "payee code"),
        ("REF-B@2026-10", "REF-B", "claim number"),
    ] {
        let reply = store
            .call("forms.resolve", json!({"text": "Ref", "form": form}))
            .await;
        let fields = field_hits(&reply);
        assert_eq!(fields.len(), 1, "{reply}");
        assert_eq!(fields[0]["name"], field, "{reply}");
        assert_eq!(fields[0]["matched_by"], "label", "{reply}");
        assert_eq!(fields[0]["matched_wording"], "Ref", "{reply}");
        assert_eq!(fields[0]["ambiguous"], false, "{reply}");
        let forms = fields[0]["forms"].as_array().expect("forms");
        assert_eq!(forms.len(), 1, "{reply}");
        assert_eq!(forms[0]["item"], "Ref", "{reply}");
        assert_eq!(
            forms[0]["form"],
            format!("form:{form_id}@2026-10"),
            "{reply}"
        );
        assert_eq!(reply["ambiguous"], false, "{reply}");
        assert_eq!(reply["form"]["form_id"], form_id, "{reply}");
    }

    let named = store
        .call(
            "forms.resolve",
            json!({"text": "claim number", "form": "REF-A"}),
        )
        .await;
    let fields = field_hits(&named);
    assert_eq!(fields.len(), 1, "a name counts whatever the form: {named}");
    assert_eq!(fields[0]["matched_by"], "name", "{named}");
    assert_eq!(
        fields[0]["forms"],
        json!([]),
        "REF-A does not print it: {named}"
    );

    let form_hits = |reply: &Value| -> usize {
        reply["hits"]
            .as_array()
            .expect("hits")
            .iter()
            .filter(|hit| hit["type"] == "form")
            .count()
    };
    let open = store.call("forms.resolve", json!({"text": "REF-B"})).await;
    assert_eq!(form_hits(&open), 1, "{open}");
    let other = store
        .call("forms.resolve", json!({"text": "REF-B", "form": "REF-A"}))
        .await;
    assert_eq!(form_hits(&other), 0, "{other}");

    let message = store
        .refused("forms.resolve", json!({"text": "Ref", "form": "REF-Z"}))
        .await;
    assert!(message.contains("REF-Z"), "{message}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_proposed_field_sharing_no_word_still_gets_the_nearest_fields_of_its_type() {
    let store = Store::new();
    store
        .call(
            "forms.load",
            json!({"document": {
                "form_id": "ADDR-1",
                "revision": "2026-09",
                "title": "Change of address",
                "source": {"url": "https://forms.example/addr-1.pdf", "sha256": "b".repeat(64)},
                "fields": [{"name": "home location", "definition": "Postal location of the household.", "value_type": "text"}],
                "items": [item("Home location", 1, 1, "text", "home location")]
            }}),
        )
        .await;
    let reply = store
        .call(
            "forms.add_item",
            json!({
                "form": "ADDR-1",
                "item": {"label": "Residence", "page": 1, "order": 2, "item_kind": "text", "filled_by": "customer"},
                "field": {"name": "residence", "definition": "Dwelling address.", "value_type": "text"}
            }),
        )
        .await;
    assert_eq!(reply["status"], "no_match", "{reply}");
    assert_eq!(reply["nearest"][0]["name"], "home location", "{reply}");
    assert_eq!(
        store
            .call("forms.resolve", json!({"text": "residence"}))
            .await["hits"],
        json!([]),
        "no field was created without a decision"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn export_refuses_rather_than_drop_a_node_that_shares_its_key() {
    let store = Store::new();
    let rule = json!({
        "text": "Sign and date the form",
        "page": 1,
        "depends_on": [{"field": "signature date"}],
        "enables": [{"form": "SIGN-1"}]
    });
    store
        .call(
            "forms.load",
            json!({"document": {
                "form_id": "SIGN-1",
                "revision": "2026-09",
                "title": "Signature page",
                "source": {"url": "https://forms.example/sign-1.pdf", "sha256": "c".repeat(64)},
                "fields": [{"name": "signature date", "definition": "Date the form is signed.", "value_type": "date"}],
                "items": [item("Signature date", 1, 1, "text", "signature date")],
                "rules": [rule.clone(), rule]
            }}),
        )
        .await;
    let message = store.refused("forms.export", json!({})).await;
    assert!(message.contains("share the key"), "{message}");
    assert!(message.contains("without loss"), "{message}");
}

#[tokio::test(flavor = "multi_thread")]
async fn lint_lists_fields_reached_only_through_values_and_items_bound_twice() {
    let store = Store::new();
    let mut red = item("Red", 1, 1, "choice", "colour");
    red["value"] = json!("red");
    let mut blue = item("Blue", 1, 2, "choice", "colour");
    blue["value"] = json!("blue");
    let loaded = store
        .call(
            "forms.load",
            json!({"document": {
                "form_id": "COLR-1",
                "revision": "2026-09",
                "title": "Colour order",
                "source": {"url": "https://forms.example/colr-1.pdf", "sha256": "d".repeat(64)},
                "fields": [
                    {
                        "name": "colour",
                        "definition": "Colour of the ordered item.",
                        "value_type": "choice",
                        "values": [
                            {"name": "red", "definition": "Red."},
                            {"name": "blue", "definition": "Blue."}
                        ]
                    },
                    {"name": "order note", "definition": "Free text about the order.", "value_type": "text"}
                ],
                "items": [red, blue, item("Order note", 1, 3, "text", "order note")]
            }}),
        )
        .await;

    let lint = store.call("forms.lint", json!({})).await;
    let without = lint["fields_without_items"]
        .as_array()
        .expect("fields_without_items");
    assert_eq!(without.len(), 1, "{lint}");
    assert_eq!(without[0]["name"], "colour", "{lint}");
    assert_eq!(without[0]["through_values"], true, "{lint}");
    assert_eq!(lint["malformed_bindings"], json!([]), "{lint}");

    let note = loaded["items"]
        .as_array()
        .expect("items")
        .iter()
        .find(|i| i["label"] == "Order note")
        .expect("the note item");
    let colour = store.call("forms.resolve", json!({"text": "colour"})).await;
    let colour_id = field_hits(&colour)[0]["id"].clone();
    store
        .call(
            "link",
            json!({"source_id": note["id"], "target_id": colour_id, "relation": "variant_of"}),
        )
        .await;
    let lint = store.call("forms.lint", json!({})).await;
    let malformed = lint["malformed_bindings"]
        .as_array()
        .expect("malformed_bindings");
    assert_eq!(malformed.len(), 1, "{lint}");
    assert_eq!(malformed[0]["label"], "Order note", "{lint}");
    assert_eq!(
        malformed[0]["reason"], "means more than one field or value",
        "{lint}"
    );
    assert_eq!(lint["clean"], false, "{lint}");
}

#[tokio::test(flavor = "multi_thread")]
async fn repeated_rule_endpoints_write_one_edge_each() {
    let store = Store::new();
    let mut document = form_b();
    let premise = document["rules"][0]["depends_on"][0].clone();
    let conclusion = document["rules"][0]["enables"][0].clone();
    document["rules"][0]["depends_on"] = json!([premise, premise]);
    document["rules"][0]["enables"] = json!([conclusion, conclusion]);
    let loaded = store
        .call("forms.load", json!({"document": document}))
        .await;
    assert_eq!(loaded["loaded"], true, "{loaded}");
    let exported = store.call("forms.export", json!({})).await;
    let edges = exported["edges"].as_array().expect("edges");
    for relation in ["depends_on", "enables"] {
        assert_eq!(
            edges
                .iter()
                .filter(|edge| edge["relation"] == relation)
                .count(),
            1,
            "{exported}"
        );
    }
    let checked = store
        .call(
            "forms.check",
            json!({"forms": [B], "answers": {"transfer": "some assets"}}),
        )
        .await;
    assert!(
        checked["findings"]
            .as_array()
            .expect("findings")
            .iter()
            .any(|f| f["kind"] == "rule_unmet"),
        "{checked}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn repeated_pending_premises_settle_to_one_edge() {
    let store = Store::new();
    store
        .call("forms.load", json!({"document": form_a()}))
        .await;
    let mut document = form_e();
    let premise = document["rules"][0]["depends_on"][0].clone();
    document["rules"][0]["depends_on"]
        .as_array_mut()
        .expect("premises")
        .push(premise);
    let loaded = store
        .call("forms.load", json!({"document": document}))
        .await;
    let item = loaded["items"]
        .as_array()
        .expect("items")
        .iter()
        .find(|item| item["label"] == "Number of shares")
        .expect("pending item");
    let decided = store.call("forms.same", json!({
        "item": item["id"],
        "new_field": {"name": "share count", "definition": "Number of shares on the certificate.", "value_type": "amount"}
    })).await;
    assert_eq!(decided["rules_settled"], json!([CERT_RULE]), "{decided}");
    let exported = store.call("forms.export", json!({})).await;
    assert_eq!(
        exported["edges"]
            .as_array()
            .expect("edges")
            .iter()
            .filter(|edge| edge["relation"] == "depends_on")
            .count(),
        2,
        "{exported}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_printed_rule_sources_its_unprinted_field_and_choice_value() {
    let store = Store::new();
    store.call("forms.load", json!({"document": {
        "form_id": "RULE-FIELD", "revision": "1", "title": "A rule-only premise",
        "source": {"url": "https://forms.example/rule-field.pdf", "sha256": "1".repeat(64)},
        "fields": [
            {"name": "trigger", "definition": "The condition named in the printed rule.", "value_type": "choice", "values": [{"name": "yes", "definition": "The condition holds."}]},
            {"name": "direct trigger", "definition": "Another printed condition.", "value_type": "text"},
            {"name": "result", "definition": "The requested detail.", "value_type": "text"},
            {"name": "unused", "definition": "A field no printed item or rule references.", "value_type": "text"}
        ],
        "items": [item("Detail", 1, 1, "text", "result")],
        "rules": [{"text": "If the condition holds, give the detail", "page": 1,
            "depends_on": [{"field": "trigger", "value": "yes"}], "enables": [{"item": "Detail"}]},
            {"text": "If the other condition is known, give the detail", "page": 1,
            "depends_on": [{"field": "direct trigger"}], "enables": [{"item": "Detail"}]}]
    }})).await;
    let lint = store.call("forms.lint", json!({})).await;
    for key in ["fields_without_items", "missing_source"] {
        let rows = lint[key].as_array().expect("lint rows");
        assert!(!rows.iter().any(|row| row["name"] == "trigger"), "{lint}");
        assert!(
            !rows.iter().any(|row| row["name"] == "direct trigger"),
            "{lint}"
        );
        assert!(rows.iter().any(|row| row["name"] == "unused"), "{lint}");
    }
    assert_eq!(lint["values_without_options"], json!([]), "{lint}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_load_warns_when_item_kind_disagrees_with_its_binding() {
    let store = Store::new();
    let mut document = form_a();
    document["items"][0]["item_kind"] = json!("choice");
    document["items"][6]["item_kind"] = json!("text");
    document["items"][6]["value"] = json!("sender");
    let loaded = store
        .call("forms.load", json!({"document": document}))
        .await;
    assert_eq!(loaded["loaded"], true, "{loaded}");
    let warnings = loaded["warnings"].as_array().expect("warnings");
    assert_eq!(warnings.len(), 2, "{loaded}");
    assert!(
        warnings.iter().any(|w| w
            .as_str()
            .is_some_and(|w| w.contains("Sender name") && w.contains("value_type \"text\""))),
        "{loaded}"
    );
    assert!(
        warnings.iter().any(|w| w
            .as_str()
            .is_some_and(|w| w.contains("Fee paid by") && w.contains("a choice value"))),
        "{loaded}"
    );
    let control = Store::new()
        .call("forms.load", json!({"document": form_a()}))
        .await;
    assert_eq!(control["warnings"], json!([]), "{control}");
}

/// Two forms that word their fields their own way: one prints the recipient
/// account number as "3 Recipient's account no.", the other prints the
/// signature date as "(a) Date".
fn wording_forms() -> [Value; 2] {
    [
        json!({
            "form_id": "PAYEE-1",
            "revision": "2026-10",
            "title": "Payee details",
            "source": {"url": "https://forms.example/payee-1.pdf", "sha256": "e".repeat(64)},
            "fields": [{
                "name": "recipient account number",
                "definition": "Number of the account that receives the payment.",
                "value_type": "identifier",
                "aliases": ["beneficiary account number"]
            }],
            "items": [item("3 Recipient's account no.", 1, 3, "text", "recipient account number")]
        }),
        json!({
            "form_id": "ATTEST-1",
            "revision": "2026-10",
            "title": "Attestation",
            "source": {"url": "https://forms.example/attest-1.pdf", "sha256": "f".repeat(64)},
            "fields": [{"name": "signature date", "definition": "Date the form is signed.", "value_type": "date"}],
            "items": [item("(a) Date", 1, 1, "text", "signature date")]
        }),
    ]
}

async fn with_wording_forms(store: Store) -> Store {
    for document in wording_forms() {
        let loaded = store
            .call("forms.load", json!({"document": document}))
            .await;
        assert_eq!(loaded["loaded"], true, "{loaded}");
    }
    store
}

#[tokio::test(flavor = "multi_thread")]
async fn resolve_climbs_from_the_exact_wording_to_initials_and_words() {
    let store = with_wording_forms(Store::new()).await;
    for (text, name, matched_by, wording) in [
        (
            "recipient account number",
            "recipient account number",
            "name",
            "recipient account number",
        ),
        (
            "Recipients account no",
            "recipient account number",
            "normalised",
            "3 Recipient's account no.",
        ),
        (
            "RAN",
            "recipient account number",
            "initials",
            "recipient account number",
        ),
        (
            "account number",
            "recipient account number",
            "words",
            "recipient account number",
        ),
        (
            "number of the account",
            "recipient account number",
            "words",
            "recipient account number",
        ),
        ("date signed", "signature date", "words", "signature date"),
        ("Date", "signature date", "label", "(a) Date"),
    ] {
        let reply = store.call("forms.resolve", json!({"text": text})).await;
        let hits = field_hits(&reply);
        assert_eq!(hits.len(), 1, "{text}: {reply}");
        assert_eq!(hits[0]["name"], name, "{text}: {reply}");
        assert_eq!(hits[0]["matched_by"], matched_by, "{text}: {reply}");
        assert_eq!(hits[0]["matched_wording"], wording, "{text}: {reply}");
        assert_eq!(reply["ambiguous"], false, "{text}: {reply}");
        let again = store.call("forms.resolve", json!({"text": text})).await;
        assert_eq!(again, reply, "{text}: the same graph gives the same answer");
    }

    let date = store.call("forms.resolve", json!({"text": "Date"})).await;
    assert_eq!(
        field_hits(&date)[0]["forms"][0]["item"],
        "(a) Date",
        "the form that prints the wording is cited: {date}"
    );
    let partial = store
        .call("forms.resolve", json!({"text": "number of the account"}))
        .await;
    let coverage = field_hits(&partial)[0]["coverage"]
        .as_f64()
        .expect("a words match carries its coverage");
    assert!((coverage - 2.0 / 3.0).abs() < 1e-9, "{partial}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_miss_names_the_nearest_fields_and_min_rung_stops_the_climb() {
    let store = with_wording_forms(Store::new()).await;

    let miss = store
        .call("forms.resolve", json!({"text": "routing number"}))
        .await;
    assert_eq!(miss["hits"], json!([]), "{miss}");
    assert_eq!(miss["total"], 0, "{miss}");
    let near = miss["near"].as_array().expect("near");
    assert_eq!(near.len(), 1, "{miss}");
    assert_eq!(near[0]["name"], "recipient account number", "{miss}");
    assert_eq!(near[0]["shared"], json!(["number"]), "{miss}");

    let nothing = store
        .call("forms.resolve", json!({"text": "postal code"}))
        .await;
    assert_eq!(nothing["near"], json!([]), "{nothing}");
    assert_eq!(
        nothing["note"], "no field shares a word with the text",
        "{nothing}"
    );

    let exact = store
        .call(
            "forms.resolve",
            json!({"text": "recipient account number", "min_rung": "exact"}),
        )
        .await;
    assert_eq!(exact["hits"].as_array().expect("hits").len(), 1, "{exact}");
    assert_eq!(exact["hits"][0]["matched_by"], "name", "{exact}");
    let words_only = store
        .call(
            "forms.resolve",
            json!({"text": "account number", "min_rung": "exact"}),
        )
        .await;
    assert_eq!(words_only["hits"], json!([]), "{words_only}");
    let initials_only = store
        .call(
            "forms.resolve",
            json!({"text": "RAN", "min_rung": "normalised"}),
        )
        .await;
    assert_eq!(initials_only["hits"], json!([]), "{initials_only}");

    for (args, refusal) in [
        (json!({"text": "date", "limit": 0}), "limit must be"),
        (json!({"text": "date", "limit": 101}), "limit must be"),
        (
            json!({"text": "date", "min_rung": "fuzzy"}),
            "min_rung must be one of",
        ),
    ] {
        let message = store.refused("forms.resolve", args).await;
        assert!(message.contains(refusal), "{message}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_partial_wording_of_a_general_field_answers_with_its_narrower_fields() {
    let scenario = Scenario::full().await;
    let reply = scenario
        .store
        .call(
            "forms.resolve",
            json!({"text": "account number of the recipient"}),
        )
        .await;
    assert_eq!(reply["ambiguous"], true, "{reply}");
    assert_eq!(
        reply["general"][0]["name"], "recipient account number",
        "{reply}"
    );
    let hits = field_hits(&reply);
    assert_eq!(
        hits.iter()
            .map(|hit| hit["name"].clone())
            .collect::<Vec<_>>(),
        [
            json!("recipient bank account number"),
            json!("recipient brokerage account number")
        ],
        "{reply}"
    );
    for hit in hits {
        assert_eq!(hit["matched_by"], "words", "{reply}");
        assert_eq!(hit["via"], "recipient account number", "{reply}");
        assert_eq!(hit["ambiguous"], true, "{reply}");
    }

    let first = scenario
        .store
        .call(
            "forms.resolve",
            json!({"text": "account number of the recipient", "limit": 1}),
        )
        .await;
    assert_eq!(first["hits"].as_array().expect("hits").len(), 1, "{first}");
    assert_eq!(
        first["total"], 2,
        "the reply says how many hits the limit left out: {first}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn the_semantic_rung_runs_only_when_named_and_never_outranks_a_lexical_hit() {
    let plain = with_wording_forms(Store::new()).await;
    let unconfigured = plain
        .call(
            "forms.resolve",
            json!({"text": "account number", "min_rung": "semantic"}),
        )
        .await;
    assert_eq!(unconfigured["semantic"]["ran"], false, "{unconfigured}");
    assert_eq!(field_hits(&unconfigured).len(), 1, "{unconfigured}");

    let store = with_wording_forms(Store::with_letter_embedder()).await;
    let lexical = store
        .call("forms.resolve", json!({"text": "account number"}))
        .await;
    assert!(lexical.get("semantic").is_none(), "{lexical}");
    assert_eq!(field_hits(&lexical).len(), 1, "{lexical}");

    let reply = store
        .call(
            "forms.resolve",
            json!({"text": "account number", "min_rung": "semantic"}),
        )
        .await;
    assert_eq!(reply["semantic"]["ran"], true, "{reply}");
    let hits = field_hits(&reply);
    assert_eq!(hits.len(), 2, "{reply}");
    assert_eq!(hits[0]["name"], "recipient account number", "{reply}");
    assert_eq!(hits[0]["matched_by"], "words", "{reply}");
    assert_eq!(hits[1]["name"], "signature date", "{reply}");
    assert_eq!(hits[1]["matched_by"], "semantic", "{reply}");
    assert!(
        hits[1]["rank"].as_u64() > hits[0]["rank"].as_u64(),
        "a semantic hit ranks below every lexical one: {reply}"
    );
    // Letter counts of "account number" and "signature date": 11 / 19.
    let similarity = hits[1]["similarity"].as_f64().expect("similarity");
    assert!((similarity - 11.0 / 19.0).abs() < 1e-9, "{reply}");
    assert_eq!(reply["semantic"]["min_similarity"], 0.5, "{reply}");
    assert_eq!(
        reply["semantic"]["embedded"], 2,
        "the text and the one wording of the one field no lexical rung found: {reply}"
    );
    let again = store
        .call(
            "forms.resolve",
            json!({"text": "account number", "min_rung": "semantic"}),
        )
        .await;
    assert_eq!(again, reply, "same graph, same answer");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_semantic_match_needs_the_similarity_floor() {
    let store = with_wording_forms(Store::with_letter_embedder()).await;
    let resolve = |text: &str, floor: f64| json!({"text": text, "min_rung": "semantic", "min_similarity": floor});

    // "signature date" sits at 11 / 19 from "account number".
    let above = store
        .call("forms.resolve", resolve("account number", 0.57))
        .await;
    assert_eq!(field_hits(&above).len(), 2, "{above}");
    let below = store
        .call("forms.resolve", resolve("account number", 0.6))
        .await;
    let hits = field_hits(&below);
    assert_eq!(hits.len(), 1, "{below}");
    assert_eq!(hits[0]["matched_by"], "words", "{below}");
    assert_eq!(below["ambiguous"], false, "{below}");
    assert_eq!(below["semantic"]["min_similarity"], 0.6, "{below}");
    assert_eq!(below["semantic"]["embedded"], 2, "{below}");

    // No lexical rung finds a field for this text; a floor no wording reaches
    // leaves it a miss, which names its nearest fields.
    let miss = store
        .call("forms.resolve", resolve("routing number", 0.99))
        .await;
    assert_eq!(miss["total"], 0, "{miss}");
    assert_eq!(
        miss["near"][0]["name"], "recipient account number",
        "{miss}"
    );
    assert_eq!(
        miss["semantic"]["embedded"], 4,
        "the text, both wordings of the account field and the date field's one: {miss}"
    );

    for floor in [json!(0), json!(-0.1), json!(1.5), json!("high")] {
        let message = store
            .refused(
                "forms.resolve",
                json!({"text": "date", "min_similarity": floor}),
            )
            .await;
        assert!(
            message.contains("min_similarity must be a number above 0 and at most 1"),
            "{floor}: {message}"
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_load_giving_one_new_alias_to_two_reused_fields_is_refused_whole() {
    let store = Store::new();
    store
        .call("forms.load", json!({"document": form_a()}))
        .await;
    let revision = json!({
        "form_id": A,
        "revision": "2026-09",
        "title": "Outgoing international wire",
        "source": {"url": "https://forms.example/wire-1-2026-09.pdf", "sha256": "8".repeat(64)},
        "fields": [
            {
                "name": "sender name",
                "definition": "Full legal name of the person sending the money.",
                "value_type": "text",
                "aliases": ["party name"]
            },
            {
                "name": "recipient name",
                "definition": "Full legal name of the person receiving the money.",
                "value_type": "text",
                "aliases": ["party name"]
            }
        ],
        "items": [
            item("Sender name", 1, 1, "text", "sender name"),
            item("Recipient name", 1, 2, "text", "recipient name")
        ]
    });
    let message = store
        .refused("forms.load", json!({"document": revision}))
        .await;
    assert!(
        message.contains("the document gives \"party name\" to more than one field"),
        "{message}"
    );
    for name in ["sender name", "recipient name"] {
        let field = store
            .call("forms.neighbourhood", json!({"node": name}))
            .await;
        assert_eq!(
            field["field"]["aliases"],
            json!([name]),
            "the refused load added no alias: {field}"
        );
    }
    let resolved = store
        .call("forms.resolve", json!({"text": "party name"}))
        .await;
    assert_eq!(resolved["total"], 0, "{resolved}");
}

/// Two new fields of one document that share a wording are refused before
/// anything is written, by name, and never reach the wording claims.
#[tokio::test(flavor = "multi_thread")]
async fn a_load_giving_one_wording_to_two_new_fields_is_refused_before_writing() {
    let field = |name: &str, aliases: Value| {
        json!({
            "name": name,
            "definition": format!("The {name} as printed on the form."),
            "value_type": "text",
            "aliases": aliases,
        })
    };
    let cases = [
        (
            [
                field("payer name", json!(["party name"])),
                field("payee name", json!(["party name"])),
            ],
            "the document gives \"party name\" to more than one field",
        ),
        (
            [
                field("payer name", json!([])),
                field("payee name", json!(["payer name"])),
            ],
            "the document gives \"payer name\" to more than one field",
        ),
        (
            [
                field("payer name", json!(["party name"])),
                field("party name", json!([])),
            ],
            "the document lists field \"party name\" twice, or as another field's alias",
        ),
    ];
    for (fields, refusal) in cases {
        let store = Store::new();
        let document = json!({
            "form_id": "PAY-1",
            "revision": "2026-01",
            "title": "Payment order",
            "source": {"url": "https://forms.example/pay-1.pdf", "sha256": "9".repeat(64)},
            "fields": fields,
            "items": [
                item("Payer name", 1, 1, "text", "payer name"),
                item("Payee name", 1, 2, "text", "payee name")
            ]
        });
        let message = store
            .refused("forms.load", json!({"document": document}))
            .await;
        assert!(message.contains(refusal), "{message}");
        assert!(!message.contains("forms_write_contended"), "{message}");
        for wording in ["payer name", "payee name", "party name"] {
            let resolved = store.call("forms.resolve", json!({"text": wording})).await;
            assert_eq!(resolved["total"], 0, "{wording}: {resolved}");
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_later_revision_keeps_the_short_aliases_of_a_field_it_reuses() {
    let store = Store::new();
    store
        .call("forms.load", json!({"document": form_a()}))
        .await;
    let revision = json!({
        "form_id": A,
        "revision": "2026-09",
        "title": "Outgoing international wire",
        "source": {"url": "https://forms.example/wire-1-2026-09.pdf", "sha256": "8".repeat(64)},
        "fields": [{
            "name": "recipient account number",
            "definition": "Number of the recipient's account at the receiving bank.",
            "value_type": "identifier",
            "aliases": ["acct no", "recipient name"]
        }],
        "items": [item("Acct no", 1, 1, "text", "acct no")]
    });
    let loaded = store
        .call("forms.load", json!({"document": revision}))
        .await;
    assert_eq!(loaded["counts"]["fields_reused"], 1, "{loaded}");
    assert_eq!(loaded["counts"]["aliases_added"], 1, "{loaded}");
    let warnings = texts_of(&loaded["warnings"]);
    assert!(
        warnings
            .iter()
            .any(|w| w.starts_with("\"recipient name\" already names")),
        "{loaded}"
    );

    let field = store
        .call(
            "forms.neighbourhood",
            json!({"node": "recipient account number"}),
        )
        .await;
    assert_eq!(
        field["field"]["aliases"],
        json!(["recipient account number", "acct no"]),
        "{field}"
    );
    let resolved = store
        .call("forms.resolve", json!({"text": "ACCT NO"}))
        .await;
    let hits = field_hits(&resolved);
    assert_eq!(hits.len(), 1, "{resolved}");
    assert_eq!(hits[0]["name"], "recipient account number", "{resolved}");
    assert_eq!(hits[0]["matched_by"], "alias", "{resolved}");
}

#[tokio::test(flavor = "multi_thread")]
async fn same_adds_the_further_wordings_it_is_given() {
    let store = Store::new();
    store
        .call("forms.load", json!({"document": form_a()}))
        .await;
    let added = store
        .call(
            "forms.add_item",
            json!({
                "form": A,
                "item": {"label": "Beneficiary account", "page": 2, "order": 1, "item_kind": "text", "filled_by": "customer"},
                "field": {"name": "recipient account number", "definition": "Number of the account at the receiving firm.", "value_type": "identifier"}
            }),
        )
        .await;
    assert_eq!(added["status"], "match", "{added}");
    let same = store
        .call(
            "forms.same",
            json!({
                "item": added["item"]["id"],
                "field": "recipient account number",
                "aliases": ["RAN", "acct no", "sender name"]
            }),
        )
        .await;
    assert_eq!(same["alias_added"], "Beneficiary account", "{same}");
    assert_eq!(same["aliases_added"], json!(["RAN", "acct no"]), "{same}");
    let warnings = texts_of(&same["warnings"]);
    assert!(
        warnings
            .iter()
            .any(|w| w.starts_with("\"sender name\" already names")),
        "{same}"
    );

    let field = store
        .call(
            "forms.neighbourhood",
            json!({"node": "recipient account number"}),
        )
        .await;
    assert_eq!(
        field["field"]["aliases"],
        json!([
            "recipient account number",
            "Beneficiary account",
            "RAN",
            "acct no"
        ]),
        "{field}"
    );
    let resolved = store
        .call("forms.resolve", json!({"text": "acct no"}))
        .await;
    assert_eq!(
        field_hits(&resolved)[0]["matched_by"],
        "alias",
        "{resolved}"
    );
}

fn texts_of(list: &Value) -> Vec<String> {
    list.as_array()
        .expect("a list")
        .iter()
        .map(|entry| entry.as_str().expect("a string").to_owned())
        .collect()
}
