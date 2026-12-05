//! A17: effective choice facts are checked through Forms without changing the frontier.

use std::sync::{Arc, Mutex};

use khive_pack_forms as _;
use khive_pack_kg as _;
use khive_pack_operation::OperationPack;
use khive_runtime::{
    AllowAllGate, Gate, GateDecision, GateError, GateRequest, KhiveRuntime, Namespace,
    PackRegistry, RequestIdentity, RuntimeConfig, VerbRegistry, VerbRegistryBuilder,
};
use khive_types::Pack;
use serde_json::{json, Value};

const TYPES: &str = "choice-domain-types";
const WRITER: &str = "choice-clerk";
const COLOR: &str = "Preferred color";
const MEMO: &str = "Memo";
const TRIGGER: &str = "Show details";
const DOCUMENT: &str = "choice-application";

fn day(n: u32) -> String {
    format!("2001-01-{n:02}T09:00:00Z")
}
fn shown(n: u32) -> String {
    format!("2001-01-{n:02}T09:00:00.000000Z")
}
fn person(key: &str) -> Value {
    json!({"kind":"person","key":key})
}

#[derive(Debug, Default)]
struct FormsGate(Mutex<Option<&'static str>>);
impl Gate for FormsGate {
    fn check(&self, request: &GateRequest) -> Result<GateDecision, GateError> {
        if self
            .0
            .lock()
            .unwrap()
            .is_some_and(|verb| request.verb == verb)
        {
            return Ok(GateDecision::Deny {
                reason: "choice test deliberately refuses this Forms read".into(),
            });
        }
        AllowAllGate.check(request)
    }
}

struct Store {
    registry: VerbRegistry,
    runtime: KhiveRuntime,
    gate: Arc<FormsGate>,
}
impl Store {
    fn empty() -> Self {
        let packs = vec!["kg".into(), "forms".into(), OperationPack::NAME.into()];
        let runtime = KhiveRuntime::new(RuntimeConfig {
            db_path: None,
            packs: packs.clone(),
            actor_id: Some(WRITER.into()),
            ..RuntimeConfig::no_embeddings()
        })
        .unwrap();
        let gate = Arc::new(FormsGate::default());
        let mut builder = VerbRegistryBuilder::new();
        builder.with_actor_id(Some(WRITER.into()));
        builder.with_gate(gate.clone());
        PackRegistry::register_packs(&packs, runtime.clone(), &mut builder).unwrap();
        let registry = builder.build().unwrap();
        registry
            .apply_schema_plans_with_map(&Default::default(), runtime.backend())
            .unwrap();
        runtime.install_edge_rules(registry.all_edge_rules());
        Self {
            registry,
            runtime,
            gate,
        }
    }
    async fn dispatch(&self, verb: &str, mut args: Value) -> Result<Value, String> {
        let publish = verb.starts_with("forms.") || verb == "operation.define";
        if publish {
            args["namespace"] = json!(TYPES);
        }
        self.registry
            .dispatch_with_identity(
                verb,
                args,
                Some(RequestIdentity {
                    namespace: if publish { TYPES } else { "local" }.into(),
                    actor_id: Some(WRITER.into()),
                    visible_namespaces: vec![TYPES.into()],
                    ..Default::default()
                }),
            )
            .await
            .map_err(|e| e.to_string())
    }
    async fn call(&self, verb: &str, args: Value) -> Value {
        self.dispatch(verb, args.clone())
            .await
            .unwrap_or_else(|e| panic!("{verb} {args}: {e}"))
    }
    async fn load(&self, document: Value, created_at: i64) -> Value {
        let form = document["form_id"].clone();
        let revision = document["revision"].clone();
        let reply = self.call("forms.load", json!({"document":document})).await;
        assert_eq!(reply["loaded"], true, "{reply}");
        let declared = self
            .call("forms.subjects", json!({"form":form,"revision":revision}))
            .await;
        let token = self
            .runtime
            .authorize(Namespace::parse(TYPES).unwrap())
            .unwrap();
        let entities = self.runtime.entities(&token).unwrap();
        let id = declared["form"]["id"].as_str().unwrap().parse().unwrap();
        let mut entity = entities.get_entity(id).await.unwrap().unwrap();
        entity.created_at = created_at;
        entities.upsert_entity(entity).await.unwrap();
        assert_eq!(
            entities.get_entity(id).await.unwrap().unwrap().created_at,
            created_at
        );
        reply
    }
    async fn setup(document: Value, definition: Value) -> (Self, String) {
        let store = Self::empty();
        store.load(document, 100).await;
        store
            .call(
                "operation.define",
                json!({"document":{"operation_types":[definition]}}),
            )
            .await;
        let opened = store
            .call(
                "operation.open",
                json!({
                    "type":"choice","observed_at":day(1),"bindings":{"holder":person("h1")}
                }),
            )
            .await;
        (store, opened["operation_id"].as_str().unwrap().to_owned())
    }
    async fn record(&self, operation: &str, item: Value) -> Value {
        self.call(
            "operation.record",
            json!({"operation":operation,"items":[item]}),
        )
        .await
    }
    async fn check(&self, operation: &str, extra: Value) -> Value {
        let mut args = json!({"operation":operation,"as_of":"2100-01-01T00:00:00Z"});
        args.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        self.call("operation.check", args).await
    }
    async fn frontier(&self, operation: &str) -> Value {
        self.call(
            "operation.frontier",
            json!({"operation":operation,"as_of":"2100-01-01T00:00:00Z"}),
        )
        .await
    }
    async fn lines(&self, form: &str) -> Vec<Value> {
        let view = self.call("forms.neighbourhood", json!({"node":form})).await;
        view["outline"].as_array().unwrap().clone()
    }
}

fn form(revision: &str, scoped: bool) -> Value {
    let mut items = json!([
        {"label":"Primary color","page":1,"order":1,"item_kind":"choice","field":COLOR,"filled_by":"holder","necessity":"optional"},
        {"label":"Secondary color","page":1,"order":2,"item_kind":"choice","field":COLOR,"filled_by":"holder","necessity":"optional"},
        {"label":"Memo","page":1,"order":3,"item_kind":"text","field":MEMO,"filled_by":"holder","necessity":"optional"},
        {"label":"Show details","page":1,"order":4,"item_kind":"text","field":TRIGGER,"filled_by":"holder","necessity":"optional"}
    ]);
    if scoped {
        for item in items.as_array_mut().unwrap() {
            item["about"] = json!("holder");
        }
    }
    json!({
        "form_id":"CHOICE","revision":revision,"title":"Choice application",
        "source":{"url":format!("https://forms.example/choice/{revision}.pdf"),"sha256":"b".repeat(64)},
        "document_type":{"id":DOCUMENT,"name":"Choice application","origin":"applicant"},
        "terms":{"kinds":["person"],"roles":["holder"]},
        "subjects":if scoped { json!([{"id":"holder","kind":"person","role":"holder","repeats":2}]) } else { json!([]) },
        "fields":[
            {"name":COLOR,"aliases":["shade"],"definition":"The selected display color.","value_type":"choice","values":[
                {"name":"Red","definition":"The red option."},{"name":"Blue","definition":"The blue option."}]},
            {"name":MEMO,"definition":"Free text supplied by the holder.","value_type":"text"},
            {"name":TRIGGER,"definition":"Whether extra detail was supplied.","value_type":"text"}
        ],"items":items,
        "rules":[{"text":"Extra details need another color","page":1,"depends_on":[{"field":TRIGGER}],"enables":[{"item":"Secondary color"}]}]
    })
}
fn definition() -> Value {
    json!({"id":"choice","version":1,
    "slots":[{"name":"holder","kind":"person","role":"holder","repeats":true}],
    "steps":[
        {"name":"submit","by":"holder","act":"sign","document_type":DOCUMENT,"outcome":true},
        {"name":"review","by":"holder","act":"review","document_type":DOCUMENT}
    ]})
}
fn fact(key: &str, field: &str, value: Value, at: u32, identity: Option<Value>) -> Value {
    let mut item =
        json!({"kind":"fact","key":key,"field":field,"value":value,"observed_at":day(at)});
    if let Some(identity) = identity {
        item["identity"] = identity;
    }
    item
}
fn domains(reply: &Value) -> Vec<Value> {
    reply["findings"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|f| f["kind"] == "value_outside_domain")
        .cloned()
        .collect()
}
fn cited(key: &str, at: u32, receipt: &Value) -> Value {
    json!({"key":key,"sequence":receipt["recorded"][0]["sequence"],"observed_at":shown(at),"recorded_by":WRITER})
}
fn color_lines(lines: &[Value], revision: &str, primary_asked: bool) -> Vec<Value> {
    lines
        .iter()
        .filter_map(|line| {
            let label = line["label"].as_str()?;
            ["Primary color", "Secondary color"]
                .contains(&label)
                .then(|| {
                    json!({
                        "form":"CHOICE","revision":revision,"line":line["id"],"item":label,
                        "asked":label == "Primary color" && primary_asked
                    })
                })
        })
        .collect()
}

#[tokio::test]
async fn a_bad_scalar_has_the_exact_choice_citation_and_a_nonchoice_fact_has_none() {
    let (store, operation) = Store::setup(form("old", false), definition()).await;
    let receipt = store
        .record(&operation, fact("bad", "shade", json!("Green"), 2, None))
        .await;
    store
        .record(&operation, fact("memo", MEMO, json!("Green"), 2, None))
        .await;
    let lines = store.lines("CHOICE").await;
    let findings = domains(&store.check(&operation, json!({})).await);
    assert_eq!(
        findings,
        vec![json!({
            "kind":"value_outside_domain","field":COLOR,"fact":cited("bad",2,&receipt),
            "value":"Green","position":null,"allowed":["Red","Blue"],
            "lines":color_lines(&lines,"old",true)
        })]
    );
}

#[tokio::test]
async fn mixed_arrays_keep_original_positions_and_equal_bad_members_are_not_deduplicated() {
    let (store, operation) = Store::setup(form("old", false), definition()).await;
    let receipt = store
        .record(
            &operation,
            fact(
                "array",
                COLOR,
                json!([" red ", "Green", "BLUE", "Green", 17]),
                2,
                None,
            ),
        )
        .await;
    let findings = domains(&store.check(&operation, json!({})).await);
    let positions: Vec<_> = findings
        .iter()
        .map(|f| (f["position"].clone(), f["value"].clone()))
        .collect();
    assert_eq!(
        positions,
        vec![
            (json!(1), json!("Green")),
            (json!(3), json!("Green")),
            (json!(4), json!(17))
        ]
    );
    for finding in findings {
        assert_eq!(finding["fact"], cited("array", 2, &receipt));
        assert_eq!(finding["field"], COLOR);
        assert_eq!(finding["allowed"], json!(["Red", "Blue"]));
        assert_eq!(finding["lines"].as_array().unwrap().len(), 2);
    }
}

#[tokio::test]
async fn disabled_lines_still_cite_the_bad_choice_and_no_printed_line_is_the_control() {
    let mut document = form("old", false);
    document["rules"][0]["enables"] = json!([{"item":"Primary color"},{"item":"Secondary color"}]);
    let (store, operation) = Store::setup(document, definition()).await;
    store
        .record(&operation, fact("bad", COLOR, json!("Green"), 2, None))
        .await;
    let findings = domains(&store.check(&operation, json!({})).await);
    assert_eq!(findings.len(), 1, "{findings:?}");
    assert_eq!(
        findings[0]["lines"],
        json!(color_lines(&store.lines("CHOICE").await, "old", false))
    );

    let mut omitted = form("new", false);
    omitted["items"]
        .as_array_mut()
        .unwrap()
        .retain(|item| item["field"] != COLOR);
    omitted["rules"] = json!([]);
    store.load(omitted, 200).await;
    assert!(domains(&store.check(&operation, json!({})).await).is_empty());
}

#[tokio::test]
async fn a_current_revision_omission_and_old_idempotent_reload_never_restore_historical_lines() {
    let old = form("old", false);
    let (store, operation) = Store::setup(old.clone(), definition()).await;
    store
        .record(&operation, fact("bad", COLOR, json!("Green"), 2, None))
        .await;
    assert_eq!(domains(&store.check(&operation, json!({})).await).len(), 1);
    let mut current = form("new", false);
    current["items"]
        .as_array_mut()
        .unwrap()
        .retain(|item| item["field"] != COLOR);
    current["rules"] = json!([]);
    // The operation cut predates this Forms revision: A15.11 still selects it.
    store.load(current, 2_000_000_000_000_000).await;
    assert!(domains(&store.check(&operation, json!({"as_of":day(3)})).await).is_empty());
    store.call("forms.load", json!({"document":old})).await;
    assert!(domains(&store.check(&operation, json!({"as_of":day(3)})).await).is_empty());
    let history = store
        .call("forms.neighbourhood", json!({"node":"CHOICE@old"}))
        .await;
    assert_eq!(
        color_lines(history["outline"].as_array().unwrap(), "old", true).len(),
        2
    );
}

#[tokio::test]
async fn correction_cuts_out_of_order_observations_and_equal_time_ties_follow_the_read_basis() {
    let (store, operation) = Store::setup(form("old", false), definition()).await;
    let bad = store
        .record(&operation, fact("bad", COLOR, json!("Green"), 2, None))
        .await;
    store
        .record(&operation, fact("correct", COLOR, json!("Red"), 4, None))
        .await;
    let before = domains(&store.check(&operation, json!({"as_of":day(3)})).await);
    assert_eq!(before.len(), 1);
    assert_eq!(before[0]["fact"], cited("bad", 2, &bad));
    for basis in ["observed", "recorded"] {
        assert!(domains(&store.check(&operation, json!({"basis":basis})).await).is_empty());
    }
    let late = store
        .record(
            &operation,
            fact("late-write", COLOR, json!("Green"), 3, None),
        )
        .await;
    assert!(domains(&store.check(&operation, json!({"basis":"observed"})).await).is_empty());
    let recorded = domains(&store.check(&operation, json!({"basis":"recorded"})).await);
    assert_eq!(recorded.len(), 1);
    assert_eq!(recorded[0]["fact"], cited("late-write", 3, &late));
    let tied = store
        .record(&operation, fact("tie-bad", COLOR, json!("Green"), 4, None))
        .await;
    for basis in ["observed", "recorded"] {
        let findings = domains(&store.check(&operation, json!({"basis":basis})).await);
        assert_eq!(findings.len(), 1);
        assert_eq!(findings[0]["fact"], cited("tie-bad", 4, &tied));
    }
    store
        .record(
            &operation,
            fact("tie-correct", COLOR, json!("Blue"), 4, None),
        )
        .await;
    for basis in ["observed", "recorded"] {
        assert!(domains(&store.check(&operation, json!({"basis":basis})).await).is_empty());
    }
}

#[tokio::test]
async fn recorded_time_cuts_keep_the_bad_fact_before_its_correction_and_preserve_a_null_actor() {
    let (seed, operation) = Store::setup(form("old", false), definition()).await;
    let receipt = seed
        .record(&operation, fact("bad", COLOR, json!("Green"), 2, None))
        .await;
    seed.record(&operation, fact("correct", COLOR, json!("Red"), 4, None))
        .await;
    let mut document = seed
        .call("operation.export_records", json!({"ids":[operation]}))
        .await;
    for record in document["operations"][0]["records"].as_array_mut().unwrap() {
        let recorded_day = match record["caller_key"].as_str() {
            Some("bad") => {
                record["recorded_by"] = Value::Null;
                3
            }
            Some("correct") => 5,
            _ => 1,
        };
        record["recorded_at_us"] = json!(chrono::DateTime::parse_from_rfc3339(&day(recorded_day))
            .unwrap()
            .timestamp_micros());
    }
    let store = Store::empty();
    store.load(form("old", false), 100).await;
    store
        .call(
            "operation.define",
            json!({"document":{"operation_types":[definition()]}}),
        )
        .await;
    store
        .call("operation.import_records", json!({"document":document}))
        .await;
    let before = domains(
        &store
            .check(&operation, json!({"basis":"recorded","as_of":day(4)}))
            .await,
    );
    assert_eq!(before.len(), 1);
    let mut citation = cited("bad", 2, &receipt);
    citation["recorded_by"] = Value::Null;
    assert_eq!(before[0]["fact"], citation);
    assert!(domains(
        &store
            .check(&operation, json!({"basis":"recorded","as_of":day(6)}))
            .await
    )
    .is_empty());
    // At the same calendar cut, observed time already includes the correction.
    assert!(domains(
        &store
            .check(&operation, json!({"basis":"observed","as_of":day(4)}))
            .await
    )
    .is_empty());
}

#[tokio::test]
async fn two_bound_identities_keep_separate_effective_facts_and_citations() {
    let (store, operation) = Store::setup(form("old", true), definition()).await;
    store.record(&operation,json!({"kind":"binding","key":"second-holder","slot":"holder","identity":person("h2"),"observed_at":day(1)})).await;
    let first = store
        .record(
            &operation,
            fact("first", COLOR, json!("Green"), 2, Some(person("h1"))),
        )
        .await;
    let second = store
        .record(
            &operation,
            fact("second", COLOR, json!("Orange"), 2, Some(person("h2"))),
        )
        .await;
    let findings = domains(&store.check(&operation, json!({})).await);
    assert_eq!(findings.len(), 2, "{findings:?}");
    for (identity, key, receipt) in [
        (person("h1"), "first", &first),
        (person("h2"), "second", &second),
    ] {
        let finding = findings.iter().find(|f| f["identity"] == identity).unwrap();
        assert_eq!(finding["fact"], cited(key, 2, receipt));
        assert_eq!(finding["lines"].as_array().unwrap().len(), 2);
    }
    store
        .record(
            &operation,
            fact(
                "first-corrected",
                COLOR,
                json!("Red"),
                3,
                Some(person("h1")),
            ),
        )
        .await;
    let findings = domains(&store.check(&operation, json!({})).await);
    assert_eq!(findings.len(), 1);
    assert_eq!(findings[0]["identity"], person("h2"));
    assert_eq!(findings[0]["fact"], cited("second", 2, &second));
}

#[tokio::test]
async fn completing_the_step_does_not_remove_its_forms_choice_finding() {
    let (store, operation) = Store::setup(form("old", false), definition()).await;
    store
        .record(&operation, fact("bad", COLOR, json!("Green"), 2, None))
        .await;
    let before = domains(&store.check(&operation, json!({})).await);
    assert_eq!(before.len(), 1);
    store.record(&operation,json!({"kind":"act","key":"submitted","step":"submit","identity":person("h1"),"observed_at":day(3)})).await;
    let frontier = store.frontier(&operation).await;
    assert_eq!(frontier["complete"], true, "{frontier}");
    assert_eq!(domains(&store.check(&operation, json!({})).await), before);
}

#[tokio::test]
async fn an_unasked_step_still_contributes_its_form_to_the_choice_check() {
    let mut type_ = definition();
    type_["rules"] = json!([
        {"step":"submit","action":"activate","when":[[{"fact":{"field":TRIGGER,"present":true}}]]},
        {"step":"review","action":"activate","when":[[{"fact":{"field":TRIGGER,"present":true}}]]}
    ]);
    let (store, operation) = Store::setup(form("old", false), type_).await;
    store
        .record(&operation, fact("bad", COLOR, json!("Green"), 2, None))
        .await;
    let frontier = store.frontier(&operation).await;
    assert_eq!(frontier["not_asked"]["count"], 2, "{frontier}");
    assert_eq!(domains(&store.check(&operation, json!({})).await).len(), 1);
}

#[tokio::test]
async fn choice_findings_need_no_after_clause_and_leave_records_graph_and_frontier_unchanged() {
    let (store, operation) = Store::setup(form("old", false), definition()).await;
    store
        .record(&operation, fact("bad", COLOR, json!("Green"), 2, None))
        .await;
    let frontier = store.frontier(&operation).await;
    let records = store
        .call("operation.export_records", json!({"ids":[operation]}))
        .await;
    let graph = store.call("forms.export", json!({})).await;
    let checked = store.check(&operation, json!({})).await;
    assert_eq!(domains(&checked).len(), 1);
    assert_eq!(checked["findings"].as_array().unwrap().len(), 1);
    assert_eq!(
        serde_json::to_vec(&store.frontier(&operation).await).unwrap(),
        serde_json::to_vec(&frontier).unwrap()
    );
    assert_eq!(
        store
            .call("operation.export_records", json!({"ids":[operation]}))
            .await,
        records
    );
    assert_eq!(store.call("forms.export", json!({})).await, graph);
}

#[tokio::test]
async fn the_existing_fact_before_step_citation_is_preserved_beside_the_choice_finding() {
    let mut type_ = definition();
    type_["facts"] = json!([{"field":COLOR,"json_type":"string","after":["submit"]}]);
    let (store, operation) = Store::setup(form("old", false), type_).await;
    let receipt = store
        .record(&operation, fact("bad", COLOR, json!("Green"), 2, None))
        .await;
    let act = store.record(&operation,json!({"kind":"act","key":"submit","step":"submit","identity":person("h1"),"observed_at":day(3)})).await;
    let frontier = store.frontier(&operation).await;
    for basis in ["observed", "recorded"] {
        let checked = store.check(&operation, json!({"basis":basis})).await;
        assert_eq!(domains(&checked).len(), 1);
        let order: Vec<_> = checked["findings"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|f| f["kind"] == "fact_before_step")
            .cloned()
            .collect();
        assert_eq!(
            order,
            vec![
                json!({"kind":"fact_before_step","field":COLOR,"identity":person("h1"),
                    "fact":cited("bad",2,&receipt),"step":"submit",
                    "act":{"sequence":act["recorded"][0]["sequence"],"observed_at":shown(3),"basis":basis,"recorded_by":WRITER}
                })
            ]
        );
    }
    assert_eq!(
        serde_json::to_vec(&store.frontier(&operation).await).unwrap(),
        serde_json::to_vec(&frontier).unwrap()
    );
}

#[tokio::test]
async fn forms_read_and_check_failures_propagate_without_an_empty_result_or_old_revision_fallback()
{
    let (store, operation) = Store::setup(form("old", false), definition()).await;
    store
        .record(&operation, fact("bad", COLOR, json!("Green"), 2, None))
        .await;
    store.load(form("current", false), 200).await;
    let good = domains(&store.check(&operation, json!({})).await);
    assert_eq!(good.len(), 1);
    assert!(good[0]["lines"]
        .as_array()
        .unwrap()
        .iter()
        .all(|line| line["revision"] == "current"));
    for verb in ["forms.subjects", "forms.choice_findings"] {
        *store.gate.0.lock().unwrap() = Some(verb);
        let error = store
            .dispatch(
                "operation.check",
                json!({"operation":operation,"as_of":day(20)}),
            )
            .await
            .unwrap_err();
        assert!(
            error.contains("choice test deliberately refuses this Forms read"),
            "{verb}: {error}"
        );
        *store.gate.0.lock().unwrap() = None;
        assert_eq!(domains(&store.check(&operation, json!({})).await), good);
    }
}

#[tokio::test]
async fn a_stating_only_choice_line_is_cited_as_not_asked_for_its_bound_identity() {
    let mut document = form("old", true);
    document["items"]
        .as_array_mut()
        .unwrap()
        .retain(|item| item["label"] != "Secondary color");
    let line = &mut document["items"][0];
    line["relation"] = json!("states");
    line.as_object_mut().unwrap().remove("filled_by");
    line.as_object_mut().unwrap().remove("necessity");
    document["rules"] = json!([]);
    let (store, operation) = Store::setup(document, definition()).await;
    let receipt = store
        .record(
            &operation,
            fact("stated", COLOR, json!("Green"), 2, Some(person("h1"))),
        )
        .await;
    let findings = domains(&store.check(&operation, json!({})).await);
    assert_eq!(findings.len(), 1, "{findings:?}");
    assert_eq!(findings[0]["identity"], person("h1"));
    assert_eq!(findings[0]["fact"], cited("stated", 2, &receipt));
    assert_eq!(
        findings[0]["lines"],
        json!(color_lines(&store.lines("CHOICE").await, "old", false))
    );
}

#[tokio::test]
async fn an_unbound_identity_and_a_former_state_line_do_not_receive_current_projected_facts() {
    let (store, operation) = Store::setup(form("old", true), definition()).await;
    store
        .record(
            &operation,
            fact("unbound", COLOR, json!("Green"), 2, Some(person("unbound"))),
        )
        .await;
    assert!(domains(&store.check(&operation, json!({})).await).is_empty());
    store
        .record(
            &operation,
            fact("bound", COLOR, json!("Green"), 2, Some(person("h1"))),
        )
        .await;
    let bound = domains(&store.check(&operation, json!({})).await);
    assert_eq!(bound.len(), 1);
    assert_eq!(bound[0]["identity"], person("h1"));

    let mut former = form("former", true);
    for item in former["items"].as_array_mut().unwrap() {
        if item["field"] == COLOR {
            item["state"] = json!("previous");
        }
    }
    store.load(former, 200).await;
    assert!(domains(&store.check(&operation, json!({})).await).is_empty());
    store.load(form("current", true), 300).await;
    let current = domains(&store.check(&operation, json!({})).await);
    assert_eq!(current.len(), 1);
    assert_eq!(current[0]["identity"], person("h1"));
    assert!(current[0]["lines"]
        .as_array()
        .unwrap()
        .iter()
        .all(|line| line["revision"] == "current"));
}
