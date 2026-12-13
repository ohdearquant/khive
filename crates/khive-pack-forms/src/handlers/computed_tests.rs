//! Computed lines (ADR-223 Amendment 12), the acceptance of A12.8.

use khive_pack_kg as _;
use khive_runtime::{
    KhiveRuntime, NamespaceToken, PackRegistry, RuntimeConfig, RuntimeError, VerbRegistry,
    VerbRegistryBuilder,
};
use khive_types::{Namespace, Pack};
use serde_json::{json, Value};
use uuid::Uuid;

use crate::handlers::{add_item, check, export, lint, load, neighbourhood, replay, Ctx};
use crate::store::{label, props, Graph, Writes};
use crate::vocab::{FORM, FORM_ITEM};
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

fn field(name: &str) -> Value {
    json!({"name": name, "definition": format!("The applicant's {name}."), "value_type": "text"})
}

fn document(items: Value) -> Value {
    json!({
        "form_id": "CL-1",
        "revision": "1",
        "title": "Computed lines",
        "source": {"url": "https://forms.example/cl-1.pdf", "sha256": "3".repeat(64)},
        "terms": {"kinds": ["person"], "roles": ["applicant"]},
        "subjects": [{"id": "applicant", "kind": "person", "role": "applicant"}],
        "sections": [{"label": "Minor", "order": 1}],
        "fields": [
            {"name": "Date of birth", "definition": "The applicant's date of birth.", "value_type": "date"},
            {"name": "Age band", "definition": "The applicant's age band.", "value_type": "choice",
             "values": [{"name": "Under 18", "definition": "Younger than 18."},
                        {"name": "18 or over", "definition": "18 or older."}]},
            field("alpha"), field("beta"), field("gamma"), field("delta"), field("sigma"),
            field("epsilon"), field("office"), field("guardian name")
        ],
        "items": items
    })
}

fn asks(label: &str, order: u32, field: &str) -> Value {
    json!({"label": label, "page": 1, "order": order, "item_kind": "text",
           "about": "applicant", "filled_by": "applicant", "field": field})
}

fn computes(label: &str, order: u32, field: &str, from: &[&str]) -> Value {
    let sources: Vec<Value> = from
        .iter()
        .map(|f| json!({"subject": "applicant", "field": f}))
        .collect();
    json!({"label": label, "page": 1, "order": order, "item_kind": "text",
           "about": "applicant", "field": field, "relation": "computes",
           "computed_from": sources})
}

fn dob() -> Value {
    asks("Date of birth", 1, "Date of birth")
}

fn age_band() -> Value {
    let mut line = computes("Age band", 2, "Age band", &["Date of birth"]);
    line["item_kind"] = json!("choice");
    line
}

/// The four-line revision: alpha asked, beta and gamma computed from alpha, delta from both.
fn chain() -> Value {
    json!([
        asks("Alpha", 1, "alpha"),
        computes("Beta", 2, "beta", &["alpha"]),
        computes("Gamma", 3, "gamma", &["alpha"]),
        computes("Delta", 4, "delta", &["beta", "gamma"])
    ])
}

fn refused(result: Result<Value, RuntimeError>) -> String {
    match result {
        Err(RuntimeError::InvalidInput(message)) => message,
        other => panic!("not refused as invalid input: {other:?}"),
    }
}

async fn graph(ctx: &Ctx<'_>) -> Graph {
    Graph::load(ctx.runtime, ctx.token).await.expect("graph")
}

/// The first object in `value` printed with `label`, as an item view gives it.
fn item_labelled<'v>(value: &'v Value, wanted: &str) -> Option<&'v Value> {
    match value {
        Value::Object(map) => {
            if map.get("label").and_then(Value::as_str) == Some(wanted)
                && map.contains_key("item_kind")
            {
                return Some(value);
            }
            map.values().find_map(|v| item_labelled(v, wanted))
        }
        Value::Array(list) => list.iter().find_map(|v| item_labelled(v, wanted)),
        _ => None,
    }
}

fn computed_entry<'v>(reply: &'v Value, wanted: &str) -> Option<&'v Value> {
    reply["computed_lines"]
        .as_array()
        .expect("computed_lines")
        .iter()
        .find(|entry| entry["label"] == wanted)
}

fn missing_of(reply: &Value, wanted: &str) -> Vec<String> {
    computed_entry(reply, wanted).unwrap_or_else(|| panic!("{wanted} is listed: {reply}"))
        ["missing_sources"]
        .as_array()
        .expect("missing_sources")
        .iter()
        .map(|s| s["field"].as_str().expect("field").to_owned())
        .collect()
}

fn findings_name(reply: &Value, wanted: &str) -> bool {
    reply["findings"]
        .as_array()
        .expect("findings")
        .iter()
        .any(|f| f.to_string().contains(wanted))
}

#[tokio::test]
async fn a_computed_line_loads_and_reads_with_its_sources() {
    let harness = Harness::new();
    let token = harness.token();
    let ctx = harness.ctx(&token);
    let loaded = load(
        &ctx,
        json!({"document": document(json!([dob(), age_band()]))}),
    )
    .await
    .expect("the revision loads");
    assert_eq!(loaded["loaded"], true, "{loaded}");
    let read = neighbourhood(&ctx, json!({"node": "CL-1"}))
        .await
        .expect("the form reads");
    let item = item_labelled(&read, "Age band").unwrap_or_else(|| panic!("Age band: {read}"));
    assert_eq!(item["relation"], "computes", "{item}");
    assert_eq!(
        item["computed_from"],
        json!([{"subject": "applicant", "field": "Date of birth"}]),
        "{item}"
    );
    assert!(item.get("filled_by").is_none(), "{item}");
    assert!(item.get("necessity").is_none(), "{item}");
}

#[tokio::test]
async fn a_chain_and_a_line_computed_from_a_stating_line_load() {
    let harness = Harness::new();
    let token = harness.token();
    let ctx = harness.ctx(&token);
    let mut items = chain();
    let list = items.as_array_mut().expect("items");
    list.push(
        json!({"label": "Sigma", "page": 1, "order": 5, "item_kind": "text",
                     "about": "applicant", "field": "sigma", "relation": "states"}),
    );
    list.push(computes("Epsilon", 6, "epsilon", &["sigma"]));
    let loaded = load(&ctx, json!({"document": document(items)}))
        .await
        .expect("the revision loads");
    assert_eq!(loaded["loaded"], true, "{loaded}");
}

#[tokio::test]
async fn load_refuses_each_malformed_declaration_and_writes_nothing() {
    let mut with_filled_by = age_band();
    with_filled_by["filled_by"] = json!("applicant");
    let mut signature = age_band();
    signature["item_kind"] = json!("signature");
    let mut without_sources = age_band();
    without_sources
        .as_object_mut()
        .expect("item")
        .remove("computed_from");
    let mut undeclared = age_band();
    undeclared["computed_from"] = json!([{"subject": "guardian", "field": "Date of birth"}]);
    let mut on_asking = dob();
    on_asking["computed_from"] = json!([{"subject": "applicant", "field": "alpha"}]);
    let mut value_bound = age_band();
    value_bound["value"] = json!("Under 18");
    let many: Vec<&str> = std::iter::repeat_n("Date of birth", 17).collect();
    let cases: Vec<(&str, Value, &str)> = vec![
        (
            "self-cycle",
            json!([computes("Beta", 1, "beta", &["beta"])]),
            "computed_cycle",
        ),
        (
            "two-line cycle",
            json!([
                computes("Beta", 1, "beta", &["gamma"]),
                computes("Gamma", 2, "gamma", &["beta"])
            ]),
            "computed_cycle",
        ),
        (
            "three-line cycle",
            json!([
                computes("Beta", 1, "beta", &["gamma"]),
                computes("Gamma", 2, "gamma", &["delta"]),
                computes("Delta", 3, "delta", &["beta"])
            ]),
            "computed_cycle",
        ),
        ("a writer", json!([dob(), with_filled_by]), "drop filled_by"),
        ("a signature", json!([dob(), signature]), "text or choice"),
        (
            "no sources",
            json!([dob(), without_sources]),
            "computed_from",
        ),
        (
            "an undeclared subject",
            json!([dob(), undeclared]),
            "does not declare",
        ),
        (
            "a source no line carries",
            json!([computes("Beta", 1, "beta", &["alpha"])]),
            "computed_source_missing",
        ),
        (
            "a collision",
            json!([
                asks("Beta asked", 1, "beta"),
                dob(),
                computes("Beta", 2, "beta", &["Date of birth"])
            ]),
            "computed_collision",
        ),
        (
            "computed_from on an asking line",
            json!([on_asking]),
            "computed_from",
        ),
        ("a value", json!([dob(), value_bound]), "drop value"),
        (
            "seventeen sources",
            json!([dob(), computes("Beta", 2, "beta", &many)]),
            "1 to 16",
        ),
    ];
    for (case, items, expected) in cases {
        let harness = Harness::new();
        let token = harness.token();
        let ctx = harness.ctx(&token);
        let message = refused(load(&ctx, json!({"document": document(items)})).await);
        assert!(message.contains(expected), "{case}: {message}");
        let held = graph(&ctx).await;
        assert!(held.of_type(FORM).is_empty(), "{case} wrote a form");
        assert!(held.of_type(FORM_ITEM).is_empty(), "{case} wrote an item");
    }
}

#[tokio::test]
async fn add_item_refuses_as_load_does_and_writes_nothing() {
    let harness = Harness::new();
    let token = harness.token();
    let ctx = harness.ctx(&token);
    load(&ctx, json!({"document": document(chain())}))
        .await
        .expect("the revision loads");
    let items_before = graph(&ctx).await.of_type(FORM_ITEM).len();
    let item = |label: &str, field: &str, from: &[&str]| {
        let mut line = computes(label, 9, field, from);
        let line_obj = line.as_object_mut().expect("item");
        line_obj.remove("field");
        line
    };
    let cases: Vec<(&str, Value, &str)> = vec![
        (
            "self-cycle",
            json!({"form": "CL-1", "item": item("Epsilon", "epsilon", &["epsilon"]), "same_as": "epsilon"}),
            "computed_cycle",
        ),
        (
            "a source not on the revision",
            json!({"form": "CL-1", "item": item("Epsilon", "epsilon", &["sigma"]), "same_as": "epsilon"}),
            "computed_source_missing",
        ),
        (
            "a collision with a computing line",
            json!({"form": "CL-1", "item": item("Beta again", "beta", &["alpha"]), "same_as": "beta"}),
            "computed_collision",
        ),
        (
            "an asking line on a computed field",
            json!({"form": "CL-1",
                   "item": {"label": "Beta asked", "page": 1, "order": 9, "item_kind": "text",
                            "about": "applicant", "filled_by": "applicant"},
                   "same_as": "beta"}),
            "computed_collision",
        ),
        (
            "a proposed field",
            json!({"form": "CL-1", "item": item("Epsilon", "epsilon", &["alpha"]),
                   "field": {"name": "epsilon two", "definition": "Another.", "value_type": "text"}}),
            "same_as",
        ),
    ];
    for (case, params, expected) in cases {
        let message = refused(add_item(&ctx, params).await);
        assert!(message.contains(expected), "{case}: {message}");
        assert_eq!(
            graph(&ctx).await.of_type(FORM_ITEM).len(),
            items_before,
            "{case} wrote an item"
        );
    }
    let added = add_item(
        &ctx,
        json!({"form": "CL-1", "item": item("Epsilon", "epsilon", &["delta", "alpha"]), "same_as": "epsilon"}),
    )
    .await
    .expect("a line computed from lines on the revision is added");
    assert_eq!(added["status"], "same", "{added}");
}

#[tokio::test]
async fn check_lists_computed_lines_and_never_asks_them() {
    let harness = Harness::new();
    let token = harness.token();
    let ctx = harness.ctx(&token);
    load(
        &ctx,
        json!({"document": document(json!([dob(), age_band()]))}),
    )
    .await
    .expect("the revision loads");

    let empty = check(&ctx, json!({"forms": ["CL-1"]}))
        .await
        .expect("check");
    assert!(findings_name(&empty, "Date of birth"), "{empty}");
    assert!(!findings_name(&empty, "Age band"), "{empty}");
    let entry = computed_entry(&empty, "Age band").expect("Age band is listed");
    assert_eq!(entry["evaluated"], false, "{entry}");
    assert_eq!(
        entry["missing_sources"],
        json!([{"subject": "applicant", "field": "Date of birth"}]),
        "{entry}"
    );

    let answered = check(
        &ctx,
        json!({"forms": ["CL-1"], "answers": [{"subject": "applicant", "field": "Date of birth", "value": "2010-01-01"}]}),
    )
    .await
    .expect("check");
    assert!(missing_of(&answered, "Age band").is_empty(), "{answered}");
    assert_eq!(
        computed_entry(&answered, "Age band").expect("listed")["evaluated"],
        false
    );

    let computed_answer = check(
        &ctx,
        json!({"forms": ["CL-1"], "answers": [{"subject": "applicant", "field": "Age band", "value": "Under 18"}]}),
    )
    .await
    .expect("check");
    let unplaced = computed_answer["unplaced_answers"]
        .as_array()
        .expect("unplaced");
    assert_eq!(unplaced.len(), 1, "{computed_answer}");
    assert!(
        unplaced[0]["reason"]
            .as_str()
            .expect("reason")
            .contains("computes"),
        "{computed_answer}"
    );
}

#[tokio::test]
async fn missing_sources_name_direct_sources_through_a_chain() {
    let harness = Harness::new();
    let token = harness.token();
    let ctx = harness.ctx(&token);
    load(&ctx, json!({"document": document(chain())}))
        .await
        .expect("the revision loads");
    let empty = check(&ctx, json!({"forms": ["CL-1"]}))
        .await
        .expect("check");
    assert_eq!(missing_of(&empty, "Beta"), vec!["alpha"], "{empty}");
    assert_eq!(missing_of(&empty, "Gamma"), vec!["alpha"], "{empty}");
    assert_eq!(
        missing_of(&empty, "Delta"),
        vec!["beta", "gamma"],
        "{empty}"
    );
    let answered = check(
        &ctx,
        json!({"forms": ["CL-1"], "answers": [{"subject": "applicant", "field": "alpha", "value": "a"}]}),
    )
    .await
    .expect("check");
    for line in ["Beta", "Gamma", "Delta"] {
        assert!(missing_of(&answered, line).is_empty(), "{line}: {answered}");
        assert_eq!(
            computed_entry(&answered, line).expect("listed")["evaluated"],
            false
        );
    }
}

#[tokio::test]
async fn check_settles_a_reverse_chain_with_linear_source_lookups() {
    use crate::text::NORMALIZATIONS;

    const N: u32 = 128;
    let harness = Harness::new();
    let token = harness.token();
    let ctx = harness.ctx(&token);
    // Graph items are visited by name. Only the last depends on an answer.
    let name = |i| format!("Line {i:03}");
    let mut items: Vec<_> = (0..N)
        .map(|i| computes(&name(i), i + 1, &name(i), &[&name(i + 1)]))
        .collect();
    items.push(asks("Input", N + 1, &name(N)));
    let mut doc = document(json!(items));
    doc["fields"] = Value::Array((0..=N).map(|i| field(&name(i))).collect());
    load(&ctx, json!({"document": doc})).await.expect("load");

    // Each source lookup folds its subject. The old fixed-point loop alone
    // needs at least N*(N+1)/2 folds. Allow room for the rest of the check.
    NORMALIZATIONS.set(0);
    let reply = check(
        &ctx,
        json!({"forms": ["CL-1"],
        "answers": [{"subject":"applicant", "field":name(N), "value":"a"}]}),
    )
    .await
    .expect("check");
    let folds = NORMALIZATIONS.get();
    let lines = reply["computed_lines"].as_array().expect("computed lines");
    assert_eq!(lines.len(), N as usize);
    for (line, i) in lines.iter().zip(0..N) {
        assert_eq!(line["label"], name(i));
        assert_eq!(line["missing_sources"], json!([]));
        assert_eq!(line["computed_from"][0]["field"], name(i + 1));
        assert_eq!(line["evaluated"], false);
    }
    assert!(folds > 0 && folds <= 24 * lines.len(), "{folds} folds");
}

#[tokio::test]
async fn a_rule_on_a_computed_line_is_unchecked_and_an_answer_to_it_holds_no_premise() {
    let harness = Harness::new();
    let token = harness.token();
    let ctx = harness.ctx(&token);
    let mut doc = document(json!([dob(), age_band(),
        {"label": "Guardian name", "page": 1, "order": 3, "item_kind": "text", "about": "applicant",
         "filled_by": "applicant", "field": "guardian name", "necessity": "optional"}]));
    doc["rules"] = json!([
        {"text": "An applicant under 18 names a guardian.", "page": 1, "necessity": "required",
         "when": {"any": [{"all": [{"field": "Age band", "value": "Under 18", "subject": "applicant"}]}]},
         "enables": [{"item": "Guardian name"}]}
    ]);
    load(&ctx, json!({"document": doc}))
        .await
        .expect("the revision loads");
    let reply = check(
        &ctx,
        json!({"forms": ["CL-1"], "answers": [{"subject": "applicant", "field": "Age band", "value": "Under 18"}]}),
    )
    .await
    .expect("check");
    let unchecked = reply["rules_unchecked"]
        .as_array()
        .expect("rules_unchecked");
    assert_eq!(unchecked.len(), 1, "{reply}");
    assert_eq!(unchecked[0]["reason"], "computed_premise", "{reply}");
    assert_eq!(
        unchecked[0]["computed"],
        json!([{"subject": "applicant", "field": "Age band"}]),
        "{reply}"
    );
    assert_eq!(unchecked[0]["pending"], json!([]), "{reply}");
    assert!(!findings_name(&reply, "Guardian name"), "{reply}");
    assert_eq!(reply["consistent"], false, "{reply}");
}

#[tokio::test]
async fn a_computing_line_out_of_force_is_not_listed() {
    let harness = Harness::new();
    let token = harness.token();
    let ctx = harness.ctx(&token);
    let mut gated = age_band();
    gated["section"] = json!("Minor");
    let mut office = asks("Office", 3, "office");
    office["necessity"] = json!("optional");
    let mut doc = document(json!([dob(), gated, office]));
    doc["rules"] = json!([
        {"text": "Where an office is named, the minor section applies.", "page": 1,
         "depends_on": [{"field": "office"}], "enables": [{"section": "Minor"}]}
    ]);
    load(&ctx, json!({"document": doc}))
        .await
        .expect("the revision loads");
    let off = check(&ctx, json!({"forms": ["CL-1"]}))
        .await
        .expect("check");
    assert!(computed_entry(&off, "Age band").is_none(), "{off}");
    let on = check(
        &ctx,
        json!({"forms": ["CL-1"], "answers": [{"subject": "applicant", "field": "office", "value": "North"}]}),
    )
    .await
    .expect("check");
    assert!(computed_entry(&on, "Age band").is_some(), "{on}");
}

#[tokio::test]
async fn lint_reads_the_revision_clean_and_flags_a_missing_source_field() {
    let harness = Harness::new();
    let token = harness.token();
    let ctx = harness.ctx(&token);
    let mut doc = document(json!([dob(), age_band()]));
    doc["fields"] = json!([
        {"name": "Date of birth", "definition": "The applicant's date of birth.", "value_type": "date"},
        {"name": "Age band", "definition": "The applicant's age band.", "value_type": "text"}
    ]);
    doc["items"][1]["item_kind"] = json!("text");
    doc.as_object_mut().expect("document").remove("sections");
    load(&ctx, json!({"document": doc}))
        .await
        .expect("the revision loads");
    let clean = lint(&ctx, json!({})).await.expect("lint");
    assert_eq!(clean["computed_lines"], json!([]), "{clean}");
    assert_eq!(clean["missing_required"], json!([]), "{clean}");
    assert_eq!(clean["clean"], true, "{clean}");

    let held = graph(&ctx).await;
    let item = held
        .of_type(FORM_ITEM)
        .into_iter()
        .find(|i| label(i) == "Age band")
        .expect("Age band");
    let mut properties = props(item);
    properties.insert(
        "computed_from".to_owned(),
        json!([{"subject": "applicant", "field": Uuid::new_v4().to_string()}]),
    );
    let mut writes = Writes::new(ctx.token);
    writes
        .update_entity(item, None, None, Some(properties))
        .expect("update");
    writes
        .commit(ctx.runtime, ctx.registry, ctx.token)
        .await
        .expect("the stored member is replaced");
    let flagged = lint(&ctx, json!({})).await.expect("lint");
    let problems = flagged["computed_lines"]
        .as_array()
        .expect("computed_lines");
    assert_eq!(problems.len(), 1, "{flagged}");
    assert!(
        problems[0]["problem"]
            .as_str()
            .expect("problem")
            .contains("computed_source_malformed"),
        "{flagged}"
    );
    assert_eq!(flagged["clean"], false, "{flagged}");
}

#[tokio::test]
async fn export_selects_format_5_and_replay_reads_it_back() {
    let plain = Harness::new();
    let plain_token = plain.token();
    let plain_ctx = plain.ctx(&plain_token);
    load(&plain_ctx, json!({"document": document(json!([dob()]))}))
        .await
        .expect("the revision loads");
    let today = export(&plain_ctx, json!({})).await.expect("export");
    assert_eq!(today["format"], "khive.forms/1", "{}", today["format"]);

    let source = Harness::new();
    let source_token = source.token();
    let source_ctx = source.ctx(&source_token);
    load(&source_ctx, json!({"document": document(chain())}))
        .await
        .expect("the revision loads");
    let exported = export(&source_ctx, json!({})).await.expect("export");
    assert_eq!(
        exported["format"], "khive.forms/5",
        "{}",
        exported["format"]
    );
    let delta = exported["nodes"]
        .as_array()
        .expect("nodes")
        .iter()
        .find(|n| n["type"] == FORM_ITEM && n["name"] == "Delta")
        .expect("Delta");
    for source in delta["properties"]["computed_from"]
        .as_array()
        .expect("computed_from")
    {
        let key = source["field"].as_str().expect("field key");
        assert!(
            Uuid::parse_str(key).is_err(),
            "a content key, not an id: {key}"
        );
        assert!(
            exported["nodes"]
                .as_array()
                .expect("nodes")
                .iter()
                .any(|n| n["key"] == key),
            "{key} names a node of the document"
        );
    }

    let mut downgraded = exported.clone();
    downgraded["format"] = json!("khive.forms/4");
    let target = Harness::new();
    let target_token = target.token();
    let target_ctx = target.ctx(&target_token);
    let message = refused(replay(&target_ctx, json!({"document": downgraded})).await);
    assert!(message.contains("khive.forms/5"), "{message}");
    assert!(
        graph(&target_ctx).await.of_type(FORM).is_empty(),
        "nothing written"
    );

    replay(&target_ctx, json!({"document": exported.clone()}))
        .await
        .expect("the document replays");
    let again = export(&target_ctx, json!({})).await.expect("export");
    assert_eq!(again["format"], exported["format"]);
    assert_eq!(again["nodes"], exported["nodes"]);
    assert_eq!(again["edges"], exported["edges"]);
    let answers = json!({"forms": ["CL-1"], "answers": [{"subject": "applicant", "field": "alpha", "value": "a"}]});
    let before = check(&source_ctx, answers.clone()).await.expect("check");
    let after = check(&target_ctx, answers).await.expect("check");
    // Ids are the namespace's own; the reply is compared by what it says of each line.
    let said = |reply: &Value| -> Vec<Value> {
        reply["computed_lines"]
            .as_array()
            .expect("computed_lines")
            .iter()
            .map(|e| {
                json!([
                    e["label"],
                    e["about"],
                    e["field"],
                    e["computed_from"],
                    e["evaluated"],
                    e["missing_sources"]
                ])
            })
            .collect()
    };
    assert_eq!(said(&before), said(&after));
    assert_eq!(said(&before).len(), 3, "{before}");
    assert_eq!(before["consistent"], after["consistent"]);
    assert_eq!(
        before["findings"].as_array().map(Vec::len),
        after["findings"].as_array().map(Vec::len)
    );
}

#[tokio::test]
async fn replay_refuses_a_cycle_before_any_write() {
    let source = Harness::new();
    let source_token = source.token();
    let source_ctx = source.ctx(&source_token);
    load(&source_ctx, json!({"document": document(chain())}))
        .await
        .expect("the revision loads");
    let mut exported = export(&source_ctx, json!({})).await.expect("export");
    let key_of = |name: &str| -> String {
        exported["nodes"]
            .as_array()
            .expect("nodes")
            .iter()
            .find(|n| n["type"] == "field" && n["name"] == name)
            .map(|n| n["key"].as_str().expect("key").to_owned())
            .unwrap_or_else(|| panic!("field {name}"))
    };
    let delta_key = key_of("delta");
    for node in exported["nodes"].as_array_mut().expect("nodes") {
        if node["type"] == FORM_ITEM && node["name"] == "Beta" {
            node["properties"]["computed_from"] =
                json!([{"subject": "applicant", "field": delta_key}]);
        }
    }
    let target = Harness::new();
    let target_token = target.token();
    let target_ctx = target.ctx(&target_token);
    let message = refused(replay(&target_ctx, json!({"document": exported})).await);
    assert!(message.contains("computed_cycle"), "{message}");
    assert!(
        graph(&target_ctx).await.of_type(FORM).is_empty(),
        "nothing written"
    );
}

/// A change made to an exported document before it is replayed.
type DocumentChange = Box<dyn FnOnce(&mut Value)>;

/// The `computed_from` a damaged store keeps, made from the one the revision loaded with.
type StoredMember = Box<dyn Fn(&Value) -> Value>;

/// The export of a namespace holding `doc` and nothing else.
async fn exported(doc: Value) -> Value {
    let source = Harness::new();
    let token = source.token();
    let ctx = source.ctx(&token);
    load(&ctx, json!({"document": doc}))
        .await
        .expect("the revision loads");
    export(&ctx, json!({})).await.expect("export")
}

fn node_mut<'v>(doc: &'v mut Value, kind: &str, name: &str) -> &'v mut Value {
    doc["nodes"]
        .as_array_mut()
        .expect("nodes")
        .iter_mut()
        .find(|n| n["type"] == kind && n["name"] == name)
        .unwrap_or_else(|| panic!("{kind} {name}"))
}

/// A stored member of the item labelled `item_label` replaced in place, as a damaged store
/// would hold it.
async fn store_member(ctx: &Ctx<'_>, item_label: &str, member: &str, value: Value) {
    let held = graph(ctx).await;
    let item = held
        .of_type(FORM_ITEM)
        .into_iter()
        .find(|i| label(i) == item_label)
        .unwrap_or_else(|| panic!("{item_label}"));
    let mut properties = props(item);
    properties.insert(member.to_owned(), value);
    let mut writes = Writes::new(ctx.token);
    writes
        .update_entity(item, None, None, Some(properties))
        .expect("update");
    writes
        .commit(ctx.runtime, ctx.registry, ctx.token)
        .await
        .expect("the stored member is replaced");
}

#[tokio::test]
async fn replay_refuses_what_load_refuses_on_a_computing_line_and_writes_nothing() {
    let source = exported(document(json!([dob(), age_band()]))).await;
    let set = |member: &'static str, value: Value| {
        move |doc: &mut Value| {
            node_mut(doc, FORM_ITEM, "Age band")["properties"][member] = value;
        }
    };
    let cases: Vec<(&str, DocumentChange, &str)> = vec![
        (
            "a writer",
            Box::new(set("filled_by", json!("applicant"))),
            "names filled_by",
        ),
        (
            "a holder",
            Box::new(set("known_to", json!("applicant"))),
            "names known_to",
        ),
        (
            "an attached document type",
            Box::new(set("document_type", json!("permit"))),
            "names document_type",
        ),
        (
            "a selection",
            Box::new(set("selects", json!(["applicant"]))),
            "names selects",
        ),
        (
            "a signature",
            Box::new(set("item_kind", json!("signature"))),
            "text or choice item",
        ),
        (
            "a necessity",
            Box::new(set("necessity", json!("required"))),
            "a replayed computing line has no necessity",
        ),
        (
            "a group",
            Box::new(set("group", json!("bands"))),
            "only a replayed one_of line has a group",
        ),
        (
            "no form_key",
            Box::new(|doc: &mut Value| {
                node_mut(doc, FORM_ITEM, "Age band")["properties"]
                    .as_object_mut()
                    .expect("properties")
                    .remove("form_key");
            }),
            "form_key",
        ),
        (
            "a bound value",
            Box::new(|doc: &mut Value| {
                let item = node_mut(doc, FORM_ITEM, "Age band")["key"].clone();
                let value = doc["nodes"]
                    .as_array()
                    .expect("nodes")
                    .iter()
                    .find(|n| n["type"] == "field_value" && n["name"] == "Under 18")
                    .map(|n| n["key"].clone())
                    .expect("the value Under 18");
                let edge = doc["edges"]
                    .as_array_mut()
                    .expect("edges")
                    .iter_mut()
                    .find(|e| e["source"] == item && e["relation"] == "variant_of")
                    .expect("the item's binding");
                edge["target"] = value;
            }),
            "binds a value of its field",
        ),
        (
            "a system document type",
            Box::new(|doc: &mut Value| {
                let document_type = doc["nodes"]
                    .as_array_mut()
                    .expect("nodes")
                    .iter_mut()
                    .find(|n| n["type"] == "document_type")
                    .expect("the revision's document type");
                document_type["properties"]["system"] = json!(true);
            }),
            "system document type",
        ),
    ];
    for (case, change, expected) in cases {
        let mut doc = source.clone();
        change(&mut doc);
        let target = Harness::new();
        let token = target.token();
        let ctx = target.ctx(&token);
        let message = refused(replay(&ctx, json!({"document": doc})).await);
        assert!(message.contains(expected), "{case}: {message}");
        let held = graph(&ctx).await;
        assert!(held.of_type(FORM).is_empty(), "{case} wrote a form");
        assert!(held.of_type(FORM_ITEM).is_empty(), "{case} wrote an item");
    }
    let target = Harness::new();
    let token = target.token();
    let ctx = target.ctx(&token);
    replay(&ctx, json!({"document": source}))
        .await
        .expect("the unchanged document replays");
}

#[tokio::test]
async fn check_refuses_a_computing_line_whose_stored_sources_cannot_be_read() {
    for (case, stored) in [
        ("not a list", json!("Date of birth")),
        ("an empty list", json!([])),
    ] {
        let harness = Harness::new();
        let token = harness.token();
        let ctx = harness.ctx(&token);
        load(
            &ctx,
            json!({"document": document(json!([dob(), age_band()]))}),
        )
        .await
        .expect("the revision loads");
        check(&ctx, json!({"forms": ["CL-1"]}))
            .await
            .expect("the undamaged revision checks");
        store_member(&ctx, "Age band", "computed_from", stored).await;
        let message = refused(check(&ctx, json!({"forms": ["CL-1"]})).await);
        assert!(
            message.contains("computed_source_malformed") && message.contains("Age band"),
            "{case}: {message}"
        );
    }
}

#[tokio::test]
async fn a_stored_source_must_name_a_field_but_its_id_remains_readable() {
    let harness = Harness::new();
    let token = harness.token();
    let ctx = harness.ctx(&token);
    load(
        &ctx,
        json!({"document": document(json!([dob(), age_band()]))}),
    )
    .await
    .expect("load");
    let form = graph(&ctx).await.of_type(FORM)[0].id;
    for id in [Uuid::nil(), form] {
        let stored = json!([{"subject": "applicant", "field": id.to_string()}]);
        store_member(&ctx, "Age band", "computed_from", stored.clone()).await;
        let message = refused(check(&ctx, json!({"forms": ["CL-1"]})).await);
        let report = lint(&ctx, json!({})).await.expect("lint");
        let problems = report["computed_lines"].as_array().expect("computed_lines");
        assert_eq!(problems.len(), 1, "{report}");
        for problem in [
            message.as_str(),
            problems[0]["problem"].as_str().expect("problem"),
        ] {
            assert!(
                problem.contains("computed_source_malformed") && problem.contains("Age band"),
                "{problem}"
            );
        }
        let read = neighbourhood(&ctx, json!({"node": "CL-1"}))
            .await
            .expect("read");
        assert_eq!(
            item_labelled(&read, "Age band").expect("item")["computed_from"],
            stored
        );
    }
}

#[tokio::test]
async fn lint_flags_each_malformed_or_misplaced_stored_computed_from() {
    let many: Vec<Value> = (0..17)
        .map(|_| json!({"subject": "applicant", "field": Uuid::new_v4().to_string()}))
        .collect();
    let cases: Vec<(&str, &str, StoredMember, &str)> = vec![
        (
            "an empty list",
            "Age band",
            Box::new(|_| json!([])),
            "computed_source_malformed",
        ),
        (
            "seventeen entries",
            "Age band",
            Box::new(move |_| json!(many.clone())),
            "computed_source_malformed",
        ),
        (
            "an extra member",
            "Age band",
            Box::new(|held| {
                let mut entry = held[0].clone();
                entry["note"] = json!("x");
                json!([entry])
            }),
            "computed_source_malformed",
        ),
        (
            "one source twice",
            "Age band",
            Box::new(|held| json!([held[0].clone(), held[0].clone()])),
            "computed_source_malformed",
        ),
        (
            "an asking line",
            "Date of birth",
            Box::new(|held| held.clone()),
            "computed_from_misplaced",
        ),
    ];
    for (case, item_label, stored, expected) in cases {
        let harness = Harness::new();
        let token = harness.token();
        let ctx = harness.ctx(&token);
        let mut doc = document(json!([dob(), age_band()]));
        doc.as_object_mut().expect("document").remove("sections");
        load(&ctx, json!({"document": doc}))
            .await
            .expect("the revision loads");
        let clean = lint(&ctx, json!({})).await.expect("lint");
        assert_eq!(clean["computed_lines"], json!([]), "{case}: {clean}");
        let held = graph(&ctx).await;
        let sources = held
            .of_type(FORM_ITEM)
            .into_iter()
            .find(|i| label(i) == "Age band")
            .map(|i| props(i)["computed_from"].clone())
            .expect("Age band keeps its sources");
        store_member(&ctx, item_label, "computed_from", stored(&sources)).await;
        let flagged = lint(&ctx, json!({})).await.expect("lint");
        let problems = flagged["computed_lines"]
            .as_array()
            .expect("computed_lines");
        assert_eq!(problems.len(), 1, "{case}: {flagged}");
        let problem = problems[0]["problem"].as_str().expect("problem");
        assert!(
            problem.contains(expected) && problem.contains(item_label),
            "{case}: {problem}"
        );
        assert_eq!(flagged["clean"], false, "{case}: {flagged}");
    }
}

#[tokio::test]
async fn a_premise_with_no_subject_on_a_computed_field_is_a_computed_premise() {
    let harness = Harness::new();
    let token = harness.token();
    let ctx = harness.ctx(&token);
    let mut doc = document(json!([dob(), age_band(),
        {"label": "Guardian name", "page": 1, "order": 3, "item_kind": "text", "about": "applicant",
         "filled_by": "applicant", "field": "guardian name", "necessity": "optional"}]));
    doc["rules"] = json!([
        {"text": "A minor names a guardian.", "page": 1, "necessity": "required",
         "when": {"any": [{"all": [{"field": "Age band", "value": "Under 18"}]}]},
         "enables": [{"item": "Guardian name"}]},
        {"text": "Any minor names a guardian.", "page": 2,
         "depends_on": [{"field": "Age band", "value": "Under 18"}],
         "enables": [{"item": "Guardian name"}]}
    ]);
    load(&ctx, json!({"document": doc}))
        .await
        .expect("the revision loads");
    let reply = check(&ctx, json!({"forms": ["CL-1"]}))
        .await
        .expect("check");
    let unchecked = reply["rules_unchecked"]
        .as_array()
        .expect("rules_unchecked");
    assert_eq!(unchecked.len(), 2, "{reply}");
    for entry in unchecked {
        assert_eq!(entry["reason"], "computed_premise", "{reply}");
        assert_eq!(
            entry["computed"],
            json!([{"subject": "applicant", "field": "Age band"}]),
            "{reply}"
        );
    }
    assert_eq!(reply["consistent"], false, "{reply}");
}

#[tokio::test]
async fn a_constraint_naming_a_computed_line_is_unchecked() {
    let harness = Harness::new();
    let token = harness.token();
    let ctx = harness.ctx(&token);
    let mut doc = document(json!([dob(), age_band(), asks("Alpha", 3, "alpha")]));
    doc["constraints"] = json!([
        {"must": "match", "text": "The band matches alpha",
         "lines": [{"subject": "applicant", "field": "Age band"}, {"subject": "applicant", "field": "alpha"}]}
    ]);
    load(&ctx, json!({"document": doc}))
        .await
        .expect("the revision loads");
    let reply = check(
        &ctx,
        json!({"forms": ["CL-1"], "answers": [{"subject": "applicant", "field": "alpha", "value": "a"}]}),
    )
    .await
    .expect("check");
    let unchecked = reply["constraints_unchecked"]
        .as_array()
        .expect("constraints_unchecked");
    assert_eq!(unchecked.len(), 1, "{reply}");
    assert!(
        unchecked[0]["reason"]
            .as_str()
            .expect("reason")
            .contains("computed"),
        "{reply}"
    );
    assert_eq!(reply["consistent"], false, "{reply}");
}

#[tokio::test]
async fn a_stating_source_is_available_without_an_answer() {
    let harness = Harness::new();
    let token = harness.token();
    let ctx = harness.ctx(&token);
    let items = json!([
        {"label": "Sigma", "page": 1, "order": 1, "item_kind": "text",
         "about": "applicant", "field": "sigma", "relation": "states"},
        computes("Epsilon", 2, "epsilon", &["sigma"])
    ]);
    load(&ctx, json!({"document": document(items)}))
        .await
        .expect("the revision loads");
    let reply = check(&ctx, json!({"forms": ["CL-1"]}))
        .await
        .expect("check");
    assert!(missing_of(&reply, "Epsilon").is_empty(), "{reply}");
}

#[tokio::test]
async fn consistent_turns_true_once_the_source_is_answered() {
    let harness = Harness::new();
    let token = harness.token();
    let ctx = harness.ctx(&token);
    let mut required = dob();
    required["necessity"] = json!("required");
    load(
        &ctx,
        json!({"document": document(json!([required, age_band()]))}),
    )
    .await
    .expect("the revision loads");
    let empty = check(&ctx, json!({"forms": ["CL-1"]}))
        .await
        .expect("check");
    assert_eq!(empty["consistent"], false, "{empty}");
    assert_eq!(
        missing_of(&empty, "Age band"),
        vec!["Date of birth"],
        "{empty}"
    );
    let answered = check(
        &ctx,
        json!({"forms": ["CL-1"], "answers": [{"subject": "applicant", "field": "Date of birth", "value": "2010-01-01"}]}),
    )
    .await
    .expect("check");
    assert!(missing_of(&answered, "Age band").is_empty(), "{answered}");
    assert_eq!(answered["findings"], json!([]), "{answered}");
    assert_eq!(answered["consistent"], true, "{answered}");
}

#[tokio::test]
async fn a_format_5_document_carrying_format_2_3_and_4_content_replays() {
    let mut doc = document(json!([
        dob(),
        age_band(),
        {"label": "Guardian name", "page": 1, "order": 3, "item_kind": "text", "about": "applicant",
         "filled_by": "applicant", "field": "guardian name", "necessity": "not_stated"}
    ]));
    doc["terms"]["roles"] = json!([{"name": "applicant", "issuer_classes": ["agency"]}]);
    doc["fields"]
        .as_array_mut()
        .expect("fields")
        .push(json!({"name": "consent", "definition": "Whether the applicant consents.", "value_type": "boolean"}));
    doc["rules"] = json!([
        {"text": "An applicant born on a given date names a guardian.", "page": 1,
         "when": {"any": [{"all": [{"field": "Date of birth", "subject": "applicant"}]}]},
         "enables": [{"item": "Guardian name"}]}
    ]);
    let source = Harness::new();
    let source_token = source.token();
    let source_ctx = source.ctx(&source_token);
    load(&source_ctx, json!({"document": doc}))
        .await
        .expect("the revision loads");
    let exported = export(&source_ctx, json!({})).await.expect("export");
    assert_eq!(
        exported["format"], "khive.forms/5",
        "{}",
        exported["format"]
    );
    let nodes = exported["nodes"].as_array().expect("nodes");
    let carries = |test: &dyn Fn(&Value) -> bool| nodes.iter().any(test);
    assert!(
        carries(&|n| n["properties"]["necessity"] == "not_stated"),
        "format 2: an explicit not_stated"
    );
    assert!(
        carries(&|n| n["properties"].get("premise_groups").is_some()),
        "format 2: grouped premises"
    );
    assert!(
        carries(&|n| n["type"] == "field" && n["properties"]["value_type"] == "boolean"),
        "format 3: a boolean field"
    );
    assert!(
        carries(&|n| n["properties"].get("role_issuer_classes").is_some()),
        "format 4: role issuer classes"
    );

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
    let answers = json!({"forms": ["CL-1"], "answers": [{"subject": "applicant", "field": "Date of birth", "value": "2010-01-01"}]});
    let before = check(&source_ctx, answers.clone()).await.expect("check");
    let after = check(&target_ctx, answers).await.expect("check");
    assert_eq!(before["consistent"], after["consistent"]);
    // Ids are the namespace's own; the lists are compared by length.
    for member in ["findings", "rules_unchecked", "constraints_unchecked"] {
        assert_eq!(
            before[member].as_array().map(Vec::len),
            after[member].as_array().map(Vec::len),
            "{member}"
        );
    }
    assert_eq!(
        computed_entry(&before, "Age band").map(|e| e["missing_sources"].clone()),
        computed_entry(&after, "Age band").map(|e| e["missing_sources"].clone())
    );
}

/// How many computing lines the deep-chain revisions below hold.
const DEPTH: usize = 100_000;

/// A revision of `len` computing lines about the applicant, line i following from the field of
/// line i - 1. Line 0 follows from the last line's field when `closed`, else from a field no line
/// carries.
fn deep_chain(len: usize, closed: bool) -> Vec<super::Line> {
    let field = |i: usize| Uuid::from_u128(i as u128 + 1);
    (0..len)
        .map(|i| {
            let from = match (i, closed) {
                (0, true) => field(len - 1),
                (0, false) => Uuid::from_u128(0),
                _ => field(i - 1),
            };
            super::Line {
                label: format!("line {i}"),
                relation: super::COMPUTES.to_owned(),
                about: Some("applicant".to_owned()),
                field: Some(field(i)),
                field_name: Some(format!("field {i}")),
                computed_from: vec![super::Source {
                    subject: "applicant".to_owned(),
                    field: from,
                    field_name: format!("source of line {i}"),
                }],
            }
        })
        .collect()
}

#[test]
fn a_chain_as_long_as_the_revision_has_no_cycle_and_keeps_the_stack_flat() {
    let lines = deep_chain(DEPTH, false);
    let computing: Vec<&super::Line> = lines.iter().collect();
    assert_eq!(super::find_cycle(&computing), None);
}

#[test]
fn a_cycle_through_every_line_of_a_long_chain_names_each_label_once() {
    let lines = deep_chain(DEPTH, true);
    let computing: Vec<&super::Line> = lines.iter().collect();
    let cycle = super::find_cycle(&computing).expect("the closed chain is a cycle");
    assert_eq!(cycle.len(), DEPTH + 1);
    assert_eq!(cycle[0], "line 0");
    assert_eq!(cycle[1], format!("line {}", DEPTH - 1));
    assert_eq!(cycle[DEPTH - 1], "line 1");
    assert_eq!(cycle[DEPTH], "line 0");
}

#[test]
fn a_long_revision_is_checked_in_one_pass_over_its_lines() {
    let mut lines = vec![super::Line {
        label: "asked".to_owned(),
        relation: "asks".to_owned(),
        about: Some("applicant".to_owned()),
        field: Some(Uuid::from_u128(0)),
        field_name: Some("asked field".to_owned()),
        computed_from: Vec::new(),
    }];
    lines.extend(deep_chain(DEPTH, false));
    super::check_revision(&lines).expect("every source is carried and nothing cycles");

    let message = match super::check_revision(&deep_chain(DEPTH, true)) {
        Err(RuntimeError::InvalidInput(message)) => message,
        other => panic!("not refused as invalid input: {other:?}"),
    };
    assert!(
        message.starts_with("computed_cycle: "),
        "{}",
        message.chars().take(120).collect::<String>()
    );
}
