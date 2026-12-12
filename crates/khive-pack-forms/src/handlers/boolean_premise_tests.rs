//! Premises on a yes/no answer (ADR-223 Amendment 14), the acceptance of A14.5.

use khive_pack_kg as _;
use khive_runtime::{
    KhiveRuntime, NamespaceToken, PackRegistry, RuntimeConfig, RuntimeError, VerbRegistry,
    VerbRegistryBuilder,
};
use khive_types::{EdgeRelation, Namespace, Pack};
use serde_json::{json, Value};

use crate::handlers::{check, export, load, premises, replay, same, Ctx};
use crate::store::Graph;
use crate::vocab::{FIELD, FORM, FORM_ITEM, FORM_RULE};
use crate::FormsPack;

struct Harness {
    runtime: KhiveRuntime,
    registry: VerbRegistry,
}

impl Harness {
    fn new() -> Self {
        let packs = vec!["kg".to_owned(), FormsPack::NAME.to_owned()];
        let config = RuntimeConfig {
            db_path: None,
            packs: packs.clone(),
            ..RuntimeConfig::no_embeddings()
        };
        let runtime = KhiveRuntime::new(config).expect("in-memory runtime");
        let mut builder = VerbRegistryBuilder::new();
        PackRegistry::register_packs(&packs, runtime.clone(), &mut builder)
            .expect("kg and forms are discovered through their factories");
        let registry = builder.build().expect("registry");
        registry
            .apply_schema_plans_with_map(&Default::default(), runtime.backend())
            .expect("pack schema installation");
        runtime.install_edge_rules(registry.all_edge_rules());
        Self { runtime, registry }
    }

    fn token(&self) -> NamespaceToken {
        self.runtime
            .authorize(Namespace::local())
            .expect("namespace")
    }

    fn ctx<'a>(&'a self, token: &'a NamespaceToken) -> Ctx<'a> {
        Ctx {
            runtime: &self.runtime,
            registry: &self.registry,
            token,
        }
    }
}

const CO_APPLICANT: &str = "Has a co-applicant";
const SECTION: &str = "Co-applicant details";
const SECTION_LINE: &str = "Co-applicant name";

fn line(label: &str, order: u32, field: &str, necessity: &str) -> Value {
    json!({"label": label, "page": 1, "order": order, "item_kind": "text", "about": "applicant",
           "filled_by": "applicant", "field": field, "necessity": necessity})
}

/// The revision of A14.5: subject `applicant`, a boolean field `Has a co-applicant` and a
/// section `Co-applicant details`, with `rules` as given.
fn document(rules: Value) -> Value {
    let mut name = line(SECTION_LINE, 2, SECTION_LINE, "required");
    name["section"] = json!(SECTION);
    let mut status = line("Marital status", 3, "Marital status", "optional");
    status["item_kind"] = json!("choice");
    json!({
        "form_id": "YN-1",
        "revision": "1",
        "title": "Yes/no premises",
        "source": {"url": "https://forms.example/yn-1.pdf", "sha256": "6".repeat(64)},
        "terms": {"kinds": ["person"], "roles": ["applicant"]},
        "subjects": [{"id": "applicant", "kind": "person", "role": "applicant"}],
        "sections": [{"label": SECTION, "order": 1}],
        "fields": [
            {"name": CO_APPLICANT, "definition": "Whether a second person applies.",
             "value_type": "boolean"},
            {"name": SECTION_LINE, "definition": "The second person's name.", "value_type": "text"},
            {"name": "Marital status", "definition": "The applicant's marital status.",
             "value_type": "choice",
             "values": [{"name": "Married", "definition": "Married."},
                        {"name": "Single", "definition": "Not married."}]},
            {"name": "Notes", "definition": "Any further notes.", "value_type": "text"}
        ],
        "items": [
            line(CO_APPLICANT, 1, CO_APPLICANT, "optional"),
            name,
            status,
            line("Notes", 4, "Notes", "required")
        ],
        "rules": rules
    })
}

fn leaf(value: Value) -> Value {
    let mut leaf = json!({"field": CO_APPLICANT, "subject": "applicant"});
    if !value.is_null() {
        leaf["value"] = value;
    }
    leaf
}

/// The rule of A14.2: a false answer enables the co-applicant section.
fn section_rule() -> Value {
    json!({"text": "Without a co-applicant the section is completed.", "page": 1,
           "when": {"any": [{"all": [leaf(json!(false))]}]},
           "enables": [{"section": SECTION}]})
}

/// A rule on the `Notes` line with the given alternatives.
fn notes_rule(alternatives: Value) -> Value {
    json!({"text": "Notes are asked on this answer.", "page": 1,
           "when": {"any": alternatives}, "enables": [{"item": "Notes"}]})
}

fn refused(result: Result<Value, RuntimeError>) -> String {
    match result {
        Err(RuntimeError::InvalidInput(message)) => message,
        other => panic!("not refused as invalid input: {other:?}"),
    }
}

fn asks(reply: &Value, field: &str) -> bool {
    reply["findings"]
        .as_array()
        .expect("findings")
        .iter()
        .any(|f| f["kind"] == "missing" && f["field"] == field)
}

async fn checked(ctx: &Ctx<'_>, answer: Option<Value>) -> Value {
    let mut args = json!({"forms": ["YN-1"]});
    if let Some(value) = answer {
        args["answers"] = json!([{"subject": "applicant", "field": CO_APPLICANT, "value": value}]);
    }
    check(ctx, args).await.expect("check")
}

async fn rule_view(ctx: &Ctx<'_>, text: &str) -> (Value, usize) {
    let graph = Graph::load(ctx.runtime, ctx.token).await.expect("graph");
    let rule = graph
        .of_type(FORM_RULE)
        .into_iter()
        .find(|r| r.name == text)
        .expect("the rule");
    let edges = graph.out(rule.id, EdgeRelation::DependsOn);
    for target in &edges {
        assert!(
            graph.is(*target, FIELD),
            "a boolean leaf depends on its field"
        );
    }
    let groups = premises::of(rule).expect("parse").expect("grouped");
    (premises::view(&graph, &groups).expect("view"), edges.len())
}

/// What a check reply says, without the namespace's own ids.
fn said(reply: &Value) -> Value {
    let mut findings: Vec<String> = reply["findings"]
        .as_array()
        .expect("findings")
        .iter()
        .map(|f| f["message"].as_str().unwrap_or_default().to_owned())
        .collect();
    findings.sort();
    let unchecked: Vec<Value> = reply["rules_unchecked"]
        .as_array()
        .expect("rules_unchecked")
        .iter()
        .map(|e| json!([e["rule"], e["reason"], e["when"], e["pending"]]))
        .collect();
    json!([
        reply["consistent"],
        findings,
        unchecked,
        reply["unresolved_answers"]
    ])
}

#[tokio::test]
async fn a_load_stores_the_boolean_leaf_with_one_edge_to_its_field() {
    let harness = Harness::new();
    let token = harness.token();
    let ctx = harness.ctx(&token);
    load(&ctx, json!({"document": document(json!([section_rule()]))}))
        .await
        .expect("the revision loads");
    let (view, edges) = rule_view(&ctx, "Without a co-applicant the section is completed.").await;
    assert_eq!(edges, 1);
    assert_eq!(
        view,
        json!({"any": [{"all": [{"field": CO_APPLICANT, "value": false, "subject": "applicant"}]}]})
    );
}

#[tokio::test]
async fn a_false_leaf_holds_on_a_false_answer_only() {
    let harness = Harness::new();
    let token = harness.token();
    let ctx = harness.ctx(&token);
    load(&ctx, json!({"document": document(json!([section_rule()]))}))
        .await
        .expect("the revision loads");

    let no = checked(&ctx, Some(json!(false))).await;
    assert!(asks(&no, SECTION_LINE), "{no}");
    let yes = checked(&ctx, Some(json!(true))).await;
    assert!(!asks(&yes, SECTION_LINE), "{yes}");
    let none = checked(&ctx, None).await;
    assert!(!asks(&none, SECTION_LINE), "{none}");
    for reply in [&no, &yes, &none] {
        assert_eq!(reply["rules_unchecked"], json!([]), "{reply}");
    }
    // The answer "false" as text is not an answer to a boolean field.
    let text = checked(&ctx, Some(json!("false"))).await;
    assert!(!asks(&text, SECTION_LINE), "{text}");
    let unresolved = text["unresolved_answers"].as_array().expect("unresolved");
    assert_eq!(unresolved.len(), 1, "{text}");
    assert_eq!(unresolved[0]["answer"], CO_APPLICANT, "{text}");
}

#[tokio::test]
async fn a_true_leaf_holds_on_true_and_a_leaf_with_no_value_on_either() {
    for (alternatives, on_true, on_false, on_none) in [
        (json!([{"all": [leaf(json!(true))]}]), true, false, false),
        (json!([{"all": [leaf(Value::Null)]}]), true, true, false),
        (
            json!([{"all": [leaf(json!(false))]}, {"all": [leaf(json!(true))]}]),
            true,
            true,
            false,
        ),
    ] {
        let harness = Harness::new();
        let token = harness.token();
        let ctx = harness.ctx(&token);
        load(
            &ctx,
            json!({"document": document(json!([notes_rule(alternatives.clone())]))}),
        )
        .await
        .expect("the revision loads");
        for (answer, expected) in [
            (Some(json!(true)), on_true),
            (Some(json!(false)), on_false),
            (None, on_none),
        ] {
            let reply = checked(&ctx, answer.clone()).await;
            assert_eq!(
                asks(&reply, "Notes"),
                expected,
                "{alternatives} {answer:?}: {reply}"
            );
        }
    }
}

#[tokio::test]
async fn depends_on_takes_a_boolean_leaf_as_when_does() {
    let harness = Harness::new();
    let token = harness.token();
    let ctx = harness.ctx(&token);
    let rule = json!({"text": "Notes are asked without a co-applicant.", "page": 1,
                      "depends_on": [{"field": CO_APPLICANT, "value": false}],
                      "enables": [{"item": "Notes"}]});
    load(&ctx, json!({"document": document(json!([rule]))}))
        .await
        .expect("the revision loads");
    let (view, edges) = rule_view(&ctx, "Notes are asked without a co-applicant.").await;
    assert_eq!(edges, 1);
    assert_eq!(
        view,
        json!({"any": [{"all": [{"field": CO_APPLICANT, "value": false}]}]})
    );
    assert!(asks(&checked(&ctx, Some(json!(false))).await, "Notes"));
    assert!(!asks(&checked(&ctx, Some(json!(true))).await, "Notes"));
}

#[tokio::test]
async fn each_refusal_writes_nothing_and_names_the_other_form() {
    let cases = [
        (
            "a JSON boolean on a choice field",
            json!({"field": "Marital status", "value": true}),
            "value_type is choice",
        ),
        (
            "a JSON boolean on a text field",
            json!({"field": "Notes", "value": false}),
            "value_type is text",
        ),
        (
            "the text false on a boolean field",
            json!({"field": CO_APPLICANT, "value": "false"}),
            "JSON value true or false",
        ),
    ];
    for (case, premise, expected) in cases {
        for form in ["when", "depends_on"] {
            let harness = Harness::new();
            let token = harness.token();
            let ctx = harness.ctx(&token);
            let before = export(&ctx, json!({})).await.expect("export");
            let mut rule = json!({"text": "A refused rule.", "page": 1,
                                  "enables": [{"item": "Notes"}]});
            rule[form] = if form == "when" {
                json!({"any": [{"all": [premise.clone()]}]})
            } else {
                json!([premise.clone()])
            };
            let message = refused(load(&ctx, json!({"document": document(json!([rule]))})).await);
            assert!(message.contains(expected), "{case} ({form}): {message}");
            let after = export(&ctx, json!({})).await.expect("export");
            assert_eq!(before, after, "{case} ({form}) wrote nothing");
        }
    }
}

/// Loads another revision whose `Has a co-applicant` means something else, so the leaf of a
/// later document naming it waits on its wording.
async fn load_another_meaning(ctx: &Ctx<'_>) {
    let mut other = document(json!([]));
    other["form_id"] = json!("OTHER-1");
    other["source"]["sha256"] = json!("7".repeat(64));
    other["fields"][0] = json!({"name": CO_APPLICANT, "definition": "Who else signs the form.",
                                "value_type": "text"});
    load(ctx, json!({"document": other}))
        .await
        .expect("the other revision loads");
}

async fn waiting_item(ctx: &Ctx<'_>) -> String {
    let graph = Graph::load(ctx.runtime, ctx.token).await.expect("graph");
    graph
        .of_type(FORM_ITEM)
        .into_iter()
        .find(|item| {
            crate::store::prop_text(item, "form_key").is_some_and(|k| k.contains("YN-1"))
                && crate::store::prop_text(item, "field_pending").is_some()
        })
        .map(|item| item.id.to_string())
        .expect("the line waiting on its wording")
}

#[tokio::test]
async fn a_waiting_leaf_binds_when_its_wording_is_decided_as_a_boolean_field() {
    let harness = Harness::new();
    let token = harness.token();
    let ctx = harness.ctx(&token);
    load_another_meaning(&ctx).await;
    load(&ctx, json!({"document": document(json!([section_rule()]))}))
        .await
        .expect("the revision loads with its rule waiting");
    let text = "Without a co-applicant the section is completed.";
    let (view, edges) = rule_view(&ctx, text).await;
    assert_eq!(edges, 0);
    assert_eq!(
        view,
        json!({"any": [{"all": [{"field": CO_APPLICANT, "value": false, "subject": "applicant"}]}]})
    );

    let item = waiting_item(&ctx).await;
    same(
        &ctx,
        json!({"item": item, "new_field": {"name": "Co-applicant present",
                                           "definition": "Whether a second person applies.",
                                           "value_type": "boolean"}}),
    )
    .await
    .expect("the wording is decided");
    let (view, edges) = rule_view(&ctx, text).await;
    assert_eq!(edges, 1);
    assert_eq!(
        view,
        json!({"any": [{"all": [{"field": "Co-applicant present", "value": false, "subject": "applicant"}]}]})
    );
    let answer = |value: bool| {
        json!({"forms": ["YN-1"], "answers": [{"subject": "applicant",
                                              "field": "Co-applicant present", "value": value}]})
    };
    let no = check(&ctx, answer(false)).await.expect("check");
    assert!(asks(&no, SECTION_LINE), "{no}");
    let yes = check(&ctx, answer(true)).await.expect("check");
    assert!(!asks(&yes, SECTION_LINE), "{yes}");
}

#[tokio::test]
async fn a_waiting_leaf_decided_as_a_text_field_warns_and_stays_unchecked() {
    let harness = Harness::new();
    let token = harness.token();
    let ctx = harness.ctx(&token);
    load_another_meaning(&ctx).await;
    load(&ctx, json!({"document": document(json!([section_rule()]))}))
        .await
        .expect("the revision loads with its rule waiting");
    let item = waiting_item(&ctx).await;
    let reply = same(
        &ctx,
        json!({"item": item, "new_field": {"name": "Co-applicant note",
                                           "definition": "A note on a second person.",
                                           "value_type": "text"}}),
    )
    .await
    .expect("the wording is decided");
    assert!(
        reply.to_string().contains("the rule stays unchecked"),
        "{reply}"
    );
    let text = "Without a co-applicant the section is completed.";
    let (_, edges) = rule_view(&ctx, text).await;
    assert_eq!(edges, 0);
    let checked = check(&ctx, json!({"forms": ["YN-1"]}))
        .await
        .expect("check");
    let listed = checked["rules_unchecked"]
        .as_array()
        .expect("rules_unchecked")
        .iter()
        .any(|entry| entry["rule"] == text);
    assert!(listed, "{checked}");
}

#[tokio::test]
async fn export_selects_format_7_and_replay_gives_the_same_checks() {
    let source = Harness::new();
    let source_token = source.token();
    let source_ctx = source.ctx(&source_token);
    load(
        &source_ctx,
        json!({"document": document(json!([section_rule()]))}),
    )
    .await
    .expect("the revision loads");
    let exported = export(&source_ctx, json!({})).await.expect("export");
    assert_eq!(
        exported["format"], "khive.forms/7",
        "{}",
        exported["format"]
    );

    let mut downgraded = exported.clone();
    downgraded["format"] = json!("khive.forms/6");
    let mut retyped = exported.clone();
    for node in retyped["nodes"].as_array_mut().expect("nodes") {
        if node["type"] == FIELD && node["name"] == CO_APPLICANT {
            node["properties"]["value_type"] = json!("text");
        }
    }
    for (case, document, expected) in [
        ("marked format 6", downgraded, "khive.forms/7"),
        ("leaf on a text field", retyped, "boolean field"),
    ] {
        let target = Harness::new();
        let target_token = target.token();
        let target_ctx = target.ctx(&target_token);
        let message = refused(replay(&target_ctx, json!({"document": document})).await);
        assert!(message.contains(expected), "{case}: {message}");
        let graph = Graph::load(target_ctx.runtime, target_ctx.token)
            .await
            .expect("graph");
        assert!(graph.of_type(FORM).is_empty(), "{case} wrote nothing");
        assert!(graph.of_type(FIELD).is_empty(), "{case} wrote nothing");
    }

    let target = Harness::new();
    let target_token = target.token();
    let target_ctx = target.ctx(&target_token);
    replay(&target_ctx, json!({"document": exported.clone()}))
        .await
        .expect("the document replays");
    let again = export(&target_ctx, json!({})).await.expect("export");
    assert_eq!(again["format"], exported["format"]);
    assert_eq!(again["nodes"], exported["nodes"]);
    assert_eq!(again["edges"], exported["edges"]);
    for answer in [
        Some(json!(false)),
        Some(json!(true)),
        Some(json!("false")),
        None,
    ] {
        let before = checked(&source_ctx, answer.clone()).await;
        let after = checked(&target_ctx, answer.clone()).await;
        assert_eq!(said(&before), said(&after), "{answer:?}");
    }
}

#[tokio::test]
async fn a_document_without_a_boolean_leaf_keeps_its_format() {
    let harness = Harness::new();
    let token = harness.token();
    let ctx = harness.ctx(&token);
    let rule = notes_rule(
        json!([{"all": [{"field": "Marital status", "value": "Married",
                                            "subject": "applicant"}]}]),
    );
    load(&ctx, json!({"document": document(json!([rule]))}))
        .await
        .expect("the revision loads");
    let exported = export(&ctx, json!({})).await.expect("export");
    assert_ne!(
        exported["format"], "khive.forms/7",
        "{}",
        exported["format"]
    );
}
