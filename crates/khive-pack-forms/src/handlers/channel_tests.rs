//! Channel premises (ADR-223 Amendment 13), the acceptance of A13.9.

use khive_pack_kg as _;
use khive_runtime::{
    KhiveRuntime, NamespaceToken, PackRegistry, RuntimeConfig, RuntimeError, VerbRegistry,
    VerbRegistryBuilder,
};
use khive_types::{EdgeRelation, Namespace, Pack};
use serde_json::{json, Value};

use crate::handlers::{check, export, lint, load, replay, Ctx};
use crate::store::{props, Graph};
use crate::vocab::{FIELD_VALUE, FORM, FORM_RULE, FORM_TERM};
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

const UNDER_18: &str = "Applicant is under 18";

fn line(label: &str, order: u32, field: &str, necessity: &str) -> Value {
    json!({"label": label, "page": 1, "order": order, "item_kind": "text", "about": "applicant",
           "filled_by": "applicant", "field": field, "necessity": necessity})
}

/// The revision of A13.9: subject `applicant`, an asking choice line `Applicant is under 18`.
fn document(rules: Value) -> Value {
    let mut under_18 = line(UNDER_18, 1, UNDER_18, "optional");
    under_18["item_kind"] = json!("choice");
    let mut guardian = line("Guardian name", 2, "Guardian name", "required");
    guardian["section"] = json!("Minor");
    json!({
        "form_id": "CH-1",
        "revision": "1",
        "title": "Channel premises",
        "source": {"url": "https://forms.example/ch-1.pdf", "sha256": "4".repeat(64)},
        "terms": {"kinds": ["person"], "roles": ["applicant"],
                  "channels": ["paper", "electronic signature", "portal"]},
        "subjects": [{"id": "applicant", "kind": "person", "role": "applicant"}],
        "sections": [{"label": "Minor", "order": 1}],
        "fields": [
            {"name": UNDER_18, "definition": "Whether the applicant is younger than 18.",
             "value_type": "choice",
             "values": [{"name": "Yes", "definition": "Younger than 18."},
                        {"name": "No", "definition": "18 or older."}]},
            {"name": "Guardian name", "definition": "The guardian's name.", "value_type": "text"},
            {"name": "Consent", "definition": "The applicant's consent.", "value_type": "text"},
            {"name": "Witness", "definition": "A witness's name.", "value_type": "text"}
        ],
        "items": [
            under_18,
            guardian,
            line("Consent", 3, "Consent", "required"),
            line("Witness", 4, "Witness", "required")
        ],
        "rules": rules
    })
}

/// A field `Residence status` this document gives one meaning.
fn residence_field() -> Value {
    json!({"name": "Residence status", "definition": "Whether the applicant is a resident.",
           "value_type": "text"})
}

/// Loads another revision whose field `Residence status` means something else, so a premise
/// of a later document naming that field waits on its wording until it is decided.
async fn load_another_residence_status(ctx: &Ctx<'_>) {
    let mut other = document(json!([]));
    other["form_id"] = json!("OTHER-1");
    other["source"]["sha256"] = json!("5".repeat(64));
    other["fields"].as_array_mut().expect("fields").push(
        json!({"name": "Residence status", "definition": "Where the applicant lives.",
                     "value_type": "text"}),
    );
    load(ctx, json!({"document": other}))
        .await
        .expect("the other revision loads");
}

fn yes_leaf() -> Value {
    json!({"field": UNDER_18, "value": "Yes", "subject": "applicant"})
}

/// The rule of A13.3.
fn channel_rule() -> Value {
    json!({"text": "Paper filings, and signed filings for a minor, add the minor section.",
           "page": 1,
           "when": {"any": [{"all": [{"channel": "paper"}]},
                            {"all": [{"channel": "electronic signature"}, yes_leaf()]}]},
           "enables": [{"section": "Minor"}]})
}

fn plain_rule() -> Value {
    json!({"text": "A minor gives consent.", "page": 1,
           "when": {"any": [{"all": [yes_leaf()]}]},
           "enables": [{"item": "Consent"}]})
}

/// A group naming two channels, which never holds.
fn never_rule() -> Value {
    json!({"text": "A paper portal filing names a witness.", "page": 1,
           "when": {"any": [{"all": [{"channel": "paper"}, {"channel": "portal"}]}]},
           "enables": [{"item": "Witness"}]})
}

fn full() -> Value {
    document(json!([channel_rule(), plain_rule(), never_rule()]))
}

fn refused(result: Result<Value, RuntimeError>) -> String {
    match result {
        Err(RuntimeError::InvalidInput(message)) => message,
        other => panic!("not refused as invalid input: {other:?}"),
    }
}

fn findings_name(reply: &Value, wanted: &str) -> bool {
    reply["findings"]
        .as_array()
        .expect("findings")
        .iter()
        .any(|f| f.to_string().contains(wanted))
}

fn unchecked<'v>(reply: &'v Value, rule: &str) -> Option<&'v Value> {
    reply["rules_unchecked"]
        .as_array()
        .expect("rules_unchecked")
        .iter()
        .find(|entry| entry["rule"] == rule)
}

fn text_of(rule: &Value) -> String {
    rule["text"].as_str().expect("rule text").to_owned()
}

async fn checked(ctx: &Ctx<'_>, channel: Option<&str>, under_18: Option<&str>) -> Value {
    let mut args = json!({"forms": ["CH-1"]});
    if let Some(channel) = channel {
        args["channel"] = json!(channel);
    }
    if let Some(value) = under_18 {
        args["answers"] = json!([{"subject": "applicant", "field": UNDER_18, "value": value}]);
    }
    check(ctx, args).await.expect("check")
}

/// What a check reply says. Ids are the namespace's own, so they are left out.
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
        .map(|e| {
            json!([
                e["rule"],
                e["reason"],
                e["channels"],
                e["when"],
                e["pending"],
                e["computed"]
            ])
        })
        .collect();
    json!([reply["consistent"], findings, unchecked, reply["channel"]])
}

fn rule_key(exported: &Value, text: &str) -> String {
    exported["nodes"]
        .as_array()
        .expect("nodes")
        .iter()
        .find(|n| n["type"] == FORM_RULE && n["name"] == text)
        .and_then(|n| n["key"].as_str())
        .expect("the rule's key")
        .to_owned()
}

#[tokio::test]
async fn a_load_stores_the_channels_and_a_rule_with_channel_leaves() {
    let harness = Harness::new();
    let token = harness.token();
    let ctx = harness.ctx(&token);
    load(&ctx, json!({"document": full()}))
        .await
        .expect("the revision loads");
    let graph = Graph::load(ctx.runtime, ctx.token).await.expect("graph");
    let mut channels: Vec<String> = graph
        .of_type(FORM_TERM)
        .into_iter()
        .filter(|t| props(t).get("list").and_then(Value::as_str) == Some("channel"))
        .map(|t| t.name.clone())
        .collect();
    channels.sort();
    assert_eq!(channels, ["electronic signature", "paper", "portal"]);

    let rule = graph
        .of_type(FORM_RULE)
        .into_iter()
        .find(|r| r.name == text_of(&channel_rule()))
        .expect("the channel rule");
    let targets = graph.out(rule.id, EdgeRelation::DependsOn);
    assert_eq!(targets.len(), 1, "its field leaves' targets only");
    assert!(graph.is(targets[0], FIELD_VALUE));
    assert_eq!(graph.get(targets[0]).expect("value").name, "Yes");
    let never = graph
        .of_type(FORM_RULE)
        .into_iter()
        .find(|r| r.name == text_of(&never_rule()))
        .expect("the two-channel rule");
    assert!(graph.out(never.id, EdgeRelation::DependsOn).is_empty());

    // The read gives both groups with their channel leaves.
    let reply = checked(&ctx, None, None).await;
    let entry = unchecked(&reply, &text_of(&channel_rule())).expect("listed");
    assert_eq!(
        entry["when"],
        json!({"any": [{"all": [{"channel": "paper"}]},
                       {"all": [{"channel": "electronic signature"}, yes_leaf()]}]}),
        "{entry}"
    );

    // A rule whose premises are channel leaves alone is not a rule without a premise.
    let report = lint(&ctx, json!({})).await.expect("lint");
    assert!(report.get("rules_without_premise").is_some(), "{report}");
    assert!(
        !report["rules_without_premise"]
            .to_string()
            .contains("A paper portal filing"),
        "{report}"
    );
}

#[tokio::test]
async fn a_named_channel_decides_the_channel_leaves() {
    let harness = Harness::new();
    let token = harness.token();
    let ctx = harness.ctx(&token);
    load(&ctx, json!({"document": full()}))
        .await
        .expect("the revision loads");

    let paper = checked(&ctx, Some("paper"), None).await;
    assert!(findings_name(&paper, "Guardian name"), "{paper}");
    assert_eq!(paper["channel"], "paper", "{paper}");

    let portal = checked(&ctx, Some("portal"), Some("Yes")).await;
    assert!(!findings_name(&portal, "Guardian name"), "{portal}");
    assert!(findings_name(&portal, "Consent"), "{portal}");

    let signed = checked(&ctx, Some("electronic signature"), Some("Yes")).await;
    assert!(findings_name(&signed, "Guardian name"), "{signed}");

    let folded = checked(&ctx, Some("Electronic  Signature"), Some("Yes")).await;
    assert!(findings_name(&folded, "Guardian name"), "{folded}");
    assert_eq!(folded["channel"], "electronic signature", "{folded}");

    for reply in [&paper, &portal, &signed] {
        assert!(
            reply["rules_unchecked"]
                .as_array()
                .expect("list")
                .is_empty(),
            "{reply}"
        );
    }
}

#[tokio::test]
async fn with_no_channel_a_channel_rule_is_unchecked_and_consistent_is_unaffected() {
    let harness = Harness::new();
    let token = harness.token();
    let ctx = harness.ctx(&token);
    load(&ctx, json!({"document": full()}))
        .await
        .expect("the revision loads");

    let yes = checked(&ctx, None, Some("Yes")).await;
    let entry = unchecked(&yes, &text_of(&channel_rule())).expect("listed");
    assert_eq!(entry["reason"], "channel_not_given", "{entry}");
    assert_eq!(
        entry["channels"],
        json!(["paper", "electronic signature"]),
        "{entry}"
    );
    assert_eq!(entry["pending"], json!([]), "{entry}");
    let never = unchecked(&yes, &text_of(&never_rule())).expect("listed");
    assert_eq!(never["channels"], json!(["paper", "portal"]), "{never}");
    // Its section is not asked, and the rule without a channel leaf is evaluated.
    assert!(!findings_name(&yes, "Guardian name"), "{yes}");
    assert!(!findings_name(&yes, "Witness"), "{yes}");
    assert!(findings_name(&yes, "Consent"), "{yes}");
    assert!(yes.get("channel").is_none(), "{yes}");
    assert_eq!(
        yes["rules_unchecked"].as_array().expect("list").len(),
        2,
        "{yes}"
    );

    let no = checked(&ctx, None, Some("No")).await;
    assert_eq!(
        no["rules_unchecked"].as_array().expect("list").len(),
        2,
        "{no}"
    );
    assert_eq!(no["consistent"], true, "{no}");
}

#[tokio::test]
async fn a_group_naming_two_channels_loads_and_never_holds() {
    let harness = Harness::new();
    let token = harness.token();
    let ctx = harness.ctx(&token);
    load(&ctx, json!({"document": full()}))
        .await
        .expect("the revision loads");
    for channel in ["paper", "portal", "electronic signature"] {
        let reply = checked(&ctx, Some(channel), Some("No")).await;
        assert!(!findings_name(&reply, "Witness"), "{channel}: {reply}");
    }
}

#[tokio::test]
async fn a_load_refuses_each_malformed_channel_leaf_and_writes_nothing() {
    let groups_17: Vec<Value> = (0..17)
        .map(|_| json!({"all": [{"channel": "paper"}]}))
        .collect();
    let cases: Vec<(&str, Value)> = vec![
        (
            "channel beside field",
            json!({"when": {"any": [{"all": [{"channel": "paper", "field": "Consent"}]}]}}),
        ),
        (
            "channel beside value",
            json!({"depends_on": [{"channel": "paper", "value": "Yes"}]}),
        ),
        (
            "channel beside subject",
            json!({"when": {"any": [{"all": [{"channel": "paper", "subject": "applicant"}]}]}}),
        ),
        (
            "channel not a string",
            json!({"when": {"any": [{"all": [{"channel": 7}]}]}}),
        ),
        (
            "empty channel",
            json!({"when": {"any": [{"all": [{"channel": " "}]}]}}),
        ),
        (
            "unknown channel",
            json!({"when": {"any": [{"all": [{"channel": "fax"}]}]}}),
        ),
        ("over the bounds", json!({"when": {"any": groups_17}})),
    ];
    for (case, premise) in cases {
        let harness = Harness::new();
        let token = harness.token();
        let ctx = harness.ctx(&token);
        let before = export(&ctx, json!({})).await.expect("export");
        let mut rule =
            json!({"text": "A malformed rule.", "page": 1, "enables": [{"item": "Witness"}]});
        for (key, value) in premise.as_object().expect("premise") {
            rule[key] = value.clone();
        }
        let message = refused(load(&ctx, json!({"document": document(json!([rule]))})).await);
        assert!(!message.is_empty(), "{case}");
        if case == "unknown channel" {
            assert!(message.contains("not a loaded channel"), "{message}");
        }
        let after = export(&ctx, json!({})).await.expect("export");
        assert_eq!(before, after, "{case} wrote nothing");
    }
}

#[tokio::test]
async fn a_check_refuses_a_bad_channel_and_a_channel_inside_an_answer() {
    let harness = Harness::new();
    let token = harness.token();
    let ctx = harness.ctx(&token);
    load(&ctx, json!({"document": full()}))
        .await
        .expect("the revision loads");
    for channel in [json!(7), json!(""), json!("fax"), json!(["paper"])] {
        let message = refused(check(&ctx, json!({"forms": ["CH-1"], "channel": channel})).await);
        assert!(message.contains("channel"), "{message}");
    }
    let message = refused(
        check(
            &ctx,
            json!({"forms": ["CH-1"], "answers": [{"subject": "applicant", "field": "Consent",
                                                  "value": "given", "channel": "paper"}]}),
        )
        .await,
    );
    assert!(message.contains("channel"), "{message}");
    let null = check(&ctx, json!({"forms": ["CH-1"], "channel": null}))
        .await
        .expect("a null channel names none");
    assert!(
        unchecked(&null, &text_of(&channel_rule())).is_some(),
        "{null}"
    );
}

#[tokio::test]
async fn a_revision_with_no_channel_leaf_checks_the_same_with_and_without_a_channel() {
    let harness = Harness::new();
    let token = harness.token();
    let ctx = harness.ctx(&token);
    load(&ctx, json!({"document": document(json!([plain_rule()]))}))
        .await
        .expect("the revision loads");
    for answer in [Some("Yes"), Some("No"), None] {
        let without = checked(&ctx, None, answer).await;
        let mut with = checked(&ctx, Some("paper"), answer).await;
        with.as_object_mut().expect("reply").remove("channel");
        assert_eq!(without, with, "{answer:?}");
    }
}

#[tokio::test]
async fn export_selects_format_6_and_replay_gives_the_same_checks() {
    let source = Harness::new();
    let source_token = source.token();
    let source_ctx = source.ctx(&source_token);
    load(&source_ctx, json!({"document": full()}))
        .await
        .expect("the revision loads");
    let exported = export(&source_ctx, json!({})).await.expect("export");
    assert_eq!(
        exported["format"], "khive.forms/6",
        "{}",
        exported["format"]
    );

    let mut downgraded = exported.clone();
    downgraded["format"] = json!("khive.forms/5");
    let target = Harness::new();
    let target_token = target.token();
    let target_ctx = target.ctx(&target_token);
    let message = refused(replay(&target_ctx, json!({"document": downgraded})).await);
    assert!(message.contains("khive.forms/6"), "{message}");
    let graph = Graph::load(target_ctx.runtime, target_ctx.token)
        .await
        .expect("graph");
    assert!(graph.of_type(FORM).is_empty(), "nothing written");
    assert!(graph.of_type(FORM_TERM).is_empty(), "nothing written");

    replay(&target_ctx, json!({"document": exported.clone()}))
        .await
        .expect("the document replays");
    let again = export(&target_ctx, json!({})).await.expect("export");
    assert_eq!(again["format"], exported["format"]);
    assert_eq!(again["nodes"], exported["nodes"]);
    assert_eq!(again["edges"], exported["edges"]);
    for (channel, answer) in [
        (Some("paper"), None),
        (None, Some("Yes")),
        (Some("electronic signature"), Some("Yes")),
        (Some("portal"), Some("Yes")),
    ] {
        let before = checked(&source_ctx, channel, answer).await;
        let after = checked(&target_ctx, channel, answer).await;
        assert_eq!(said(&before), said(&after), "{channel:?} {answer:?}");
    }
}

#[tokio::test]
async fn replay_refuses_channel_content_it_cannot_read() {
    // A channel term alone selects format 6.
    let source = Harness::new();
    let source_token = source.token();
    let source_ctx = source.ctx(&source_token);
    load(
        &source_ctx,
        json!({"document": document(json!([plain_rule()]))}),
    )
    .await
    .expect("the revision loads");
    let mut terms_only = export(&source_ctx, json!({})).await.expect("export");
    assert_eq!(terms_only["format"], "khive.forms/6");
    terms_only["format"] = json!("khive.forms/5");

    // A channel leaf that names no channel term of the document.
    let full_source = Harness::new();
    let full_token = full_source.token();
    let full_ctx = full_source.ctx(&full_token);
    load(&full_ctx, json!({"document": full()}))
        .await
        .expect("the revision loads");
    let mut orphan = export(&full_ctx, json!({})).await.expect("export");
    orphan["nodes"]
        .as_array_mut()
        .expect("nodes")
        .retain(|n| !(n["type"] == FORM_TERM && n["name"] == "portal"));

    for (case, document, expected) in [
        ("term in format 5", terms_only, "khive.forms/6"),
        ("leaf without its term", orphan, "names no channel term"),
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
        assert!(graph.of_type(FORM_TERM).is_empty(), "{case} wrote nothing");
    }
}

#[tokio::test]
async fn a_channel_rule_on_a_computed_line_is_unchecked_as_computed_on_every_call() {
    let harness = Harness::new();
    let token = harness.token();
    let ctx = harness.ctx(&token);
    let mut doc = full();
    doc["fields"].as_array_mut().expect("fields").extend([
        json!({"name": "Date of birth", "definition": "The applicant's date of birth.",
               "value_type": "date"}),
        json!({"name": "Age band", "definition": "The applicant's age band.",
               "value_type": "choice",
               "values": [{"name": "Under 18", "definition": "Younger than 18."},
                          {"name": "18 or over", "definition": "18 or older."}]}),
    ]);
    doc["items"].as_array_mut().expect("items").extend([
        line("Date of birth", 5, "Date of birth", "optional"),
        json!({"label": "Age band", "page": 1, "order": 6, "item_kind": "choice",
               "about": "applicant", "field": "Age band", "relation": "computes",
               "computed_from": [{"subject": "applicant", "field": "Date of birth"}]}),
    ]);
    let rule = json!({"text": "A paper filing for a minor by age band adds the minor section.",
        "page": 1,
        "when": {"any": [{"all": [{"channel": "paper"},
                                  {"field": "Age band", "value": "Under 18", "subject": "applicant"}]}]},
        "enables": [{"section": "Minor"}]});
    // A rule that also waits on a wording is listed as computed as well: no
    // answer, decided wording or channel makes it evaluable.
    let worded = json!({"text": "A paper filing for a resident minor names a witness.",
        "page": 1,
        "when": {"any": [{"all": [{"channel": "paper"},
                                  {"field": "Age band", "value": "Under 18", "subject": "applicant"},
                                  {"field": "Residence status"}]}]},
        "enables": [{"item": "Witness"}]});
    doc["rules"] = json!([rule.clone(), worded.clone()]);
    doc["fields"]
        .as_array_mut()
        .expect("fields")
        .push(residence_field());
    load_another_residence_status(&ctx).await;
    load(&ctx, json!({"document": doc}))
        .await
        .expect("the revision loads");
    let text = text_of(&rule);

    let worded_text = text_of(&worded);

    for (channel, names_none) in [(Some("paper"), false), (None, true)] {
        let reply = checked(&ctx, channel, None).await;
        for (rule, pending) in [(&text, 0), (&worded_text, 1)] {
            let entry = unchecked(&reply, rule).expect("listed");
            assert_eq!(entry["reason"], "computed_premise", "{entry}");
            assert_eq!(
                entry["pending"].as_array().map(Vec::len),
                Some(pending),
                "{entry}"
            );
            if names_none {
                assert_eq!(entry["channels"], json!(["paper"]), "{entry}");
            } else {
                assert!(entry.get("channels").is_none(), "{entry}");
            }
        }
    }

    // A khive.forms/6 export holding the computed line replays with the same replies.
    let exported = export(&ctx, json!({})).await.expect("export");
    assert_eq!(exported["format"], "khive.forms/6");
    let target = Harness::new();
    let target_token = target.token();
    let target_ctx = target.ctx(&target_token);
    replay(&target_ctx, json!({"document": exported.clone()}))
        .await
        .expect("the document replays");
    let again = export(&target_ctx, json!({})).await.expect("export");
    assert_eq!(again["nodes"], exported["nodes"]);
    assert_eq!(again["edges"], exported["edges"]);
    for (channel, answer) in [
        (Some("paper"), None),
        (None, None),
        (Some("portal"), Some("Yes")),
    ] {
        let before = checked(&ctx, channel, answer).await;
        let after = checked(&target_ctx, channel, answer).await;
        assert_eq!(said(&before), said(&after), "{channel:?} {answer:?}");
    }
}

#[tokio::test]
async fn a_channel_leaf_is_kept_under_the_term_name_and_replay_refuses_an_alias() {
    let harness = Harness::new();
    let token = harness.token();
    let ctx = harness.ctx(&token);
    let rule = json!({"text": "A signed filing names a witness.", "page": 1,
                      "when": {"any": [{"all": [{"channel": "e-signature"}]}]},
                      "enables": [{"item": "Witness"}]});
    let mut doc = document(json!([rule.clone()]));
    doc["terms"]["channels"] = json!(["paper",
        {"name": "electronic signature", "aliases": ["e-signature"]}, "portal"]);
    load(&ctx, json!({"document": doc}))
        .await
        .expect("the revision loads");
    // The load keeps the leaf under the term's own name, so a check holds it.
    let signed = checked(&ctx, Some("electronic signature"), None).await;
    assert!(findings_name(&signed, "Witness"), "{signed}");
    let by_alias = checked(&ctx, Some("e-signature"), None).await;
    assert!(findings_name(&by_alias, "Witness"), "{by_alias}");
    let portal = checked(&ctx, Some("portal"), None).await;
    assert!(!findings_name(&portal, "Witness"), "{portal}");

    let exported = export(&ctx, json!({})).await.expect("export");
    let key = rule_key(&exported, &text_of(&rule));
    let mut aliased = exported.clone();
    for node in aliased["nodes"].as_array_mut().expect("nodes") {
        if node["key"] == key.as_str() {
            let leaf = &mut node["properties"]["premise_groups"][0][0];
            assert_eq!(leaf["channel"], "electronic signature", "{leaf}");
            leaf["channel"] = json!("e-signature");
        }
    }
    let target = Harness::new();
    let target_token = target.token();
    let target_ctx = target.ctx(&target_token);
    let message = refused(replay(&target_ctx, json!({"document": aliased})).await);
    assert!(message.contains("by the term's own name"), "{message}");
    let graph = Graph::load(target_ctx.runtime, target_ctx.token)
        .await
        .expect("graph");
    assert!(graph.of_type(FORM).is_empty(), "nothing written");
    assert!(graph.of_type(FORM_TERM).is_empty(), "nothing written");

    replay(&target_ctx, json!({"document": exported}))
        .await
        .expect("the document as exported replays");
    let replayed = checked(&target_ctx, Some("e-signature"), None).await;
    assert!(findings_name(&replayed, "Witness"), "{replayed}");
}

#[tokio::test]
async fn a_rule_on_channel_leaves_alone_fires_on_its_channel_only() {
    let harness = Harness::new();
    let token = harness.token();
    let ctx = harness.ctx(&token);
    let witness = json!({"text": "A portal filing names a witness.", "page": 1,
        "when": {"any": [{"all": [{"channel": "portal"}]}]}, "enables": [{"item": "Witness"}]});
    let minor = json!({"text": "A paper filing adds the minor section.", "page": 1,
        "when": {"any": [{"all": [{"channel": "paper"}]}]}, "enables": [{"section": "Minor"}]});
    // depends_on takes a channel leaf as when does.
    let consent = json!({"text": "A signed filing gives consent.", "page": 1,
        "depends_on": [{"channel": "electronic signature"}], "enables": [{"item": "Consent"}]});
    let rules = [witness, minor, consent];
    load(&ctx, json!({"document": document(json!(rules))}))
        .await
        .expect("the revision loads");
    let graph = Graph::load(ctx.runtime, ctx.token).await.expect("graph");
    for rule in &rules {
        let stored = graph
            .of_type(FORM_RULE)
            .into_iter()
            .find(|r| r.name == text_of(rule))
            .expect("the rule");
        assert!(graph.out(stored.id, EdgeRelation::DependsOn).is_empty());
    }

    let labels = ["Witness", "Guardian name", "Consent"];
    for (channel, fires) in [
        ("portal", "Witness"),
        ("paper", "Guardian name"),
        ("electronic signature", "Consent"),
    ] {
        let reply = checked(&ctx, Some(channel), None).await;
        for label in labels {
            assert_eq!(
                findings_name(&reply, label),
                label == fires,
                "{channel} {label}: {reply}"
            );
        }
        assert_eq!(reply["rules_unchecked"], json!([]), "{reply}");
    }
    let none = checked(&ctx, None, None).await;
    for label in labels {
        assert!(!findings_name(&none, label), "{label}: {none}");
    }
    assert_eq!(
        none["rules_unchecked"].as_array().expect("list").len(),
        3,
        "{none}"
    );
    assert_eq!(none["consistent"], true, "{none}");
}

#[tokio::test]
async fn a_rule_waiting_on_a_channel_and_a_wording_makes_consistent_false() {
    let harness = Harness::new();
    let token = harness.token();
    let ctx = harness.ctx(&token);
    let rule = json!({"text": "A paper filing by a resident names a witness.", "page": 1,
        "when": {"any": [{"all": [{"channel": "paper"}, {"field": "Residence status"}]}]},
        "enables": [{"item": "Witness"}]});
    let mut doc = document(json!([channel_rule(), plain_rule(), rule.clone()]));
    doc["fields"]
        .as_array_mut()
        .expect("fields")
        .push(residence_field());
    load_another_residence_status(&ctx).await;
    load(&ctx, json!({"document": doc}))
        .await
        .expect("the revision loads");

    let none = checked(&ctx, None, Some("No")).await;
    let entry = unchecked(&none, &text_of(&rule)).expect("listed");
    assert_eq!(entry["reason"], "channel_not_given", "{entry}");
    assert_eq!(entry["channels"], json!(["paper"]), "{entry}");
    assert_eq!(
        entry["pending"].as_array().map(Vec::len),
        Some(1),
        "{entry}"
    );
    // The channel rule beside it waits on the channel alone and is not what
    // turns consistent false.
    let only_channel = unchecked(&none, &text_of(&channel_rule())).expect("listed");
    assert_eq!(only_channel["pending"], json!([]), "{only_channel}");
    assert!(
        none["findings"].as_array().expect("findings").is_empty(),
        "{none}"
    );
    assert_eq!(none["consistent"], false, "{none}");

    // With the channel given, it waits on the wording alone.
    let paper = checked(&ctx, Some("paper"), Some("No")).await;
    let entry = unchecked(&paper, &text_of(&rule)).expect("listed");
    assert!(entry.get("reason").is_none(), "{entry}");
    assert_eq!(paper["consistent"], false, "{paper}");
}

#[tokio::test]
async fn replay_refuses_premise_edges_that_disagree_with_a_channel_rule() {
    let source = Harness::new();
    let source_token = source.token();
    let source_ctx = source.ctx(&source_token);
    load(&source_ctx, json!({"document": full()}))
        .await
        .expect("the revision loads");
    let exported = export(&source_ctx, json!({})).await.expect("export");
    let channel_key = rule_key(&exported, &text_of(&channel_rule()));
    let never_key = rule_key(&exported, &text_of(&never_rule()));
    let is_premise_of =
        |edge: &Value, key: &str| edge["relation"] == "depends_on" && edge["source"] == key;

    // An edge from the rule whose premises are channel leaves alone.
    let mut extra = exported.clone();
    let mut stray = exported["edges"]
        .as_array()
        .expect("edges")
        .iter()
        .find(|edge| is_premise_of(edge, &channel_key))
        .cloned()
        .expect("the channel rule's premise edge");
    stray["source"] = json!(never_key);
    extra["edges"].as_array_mut().expect("edges").push(stray);
    // The channel rule without the edge of its bound leaf.
    let mut missing = exported.clone();
    missing["edges"]
        .as_array_mut()
        .expect("edges")
        .retain(|edge| !is_premise_of(edge, &channel_key));

    for (case, document) in [("extra edge", extra), ("missing edge", missing)] {
        let target = Harness::new();
        let target_token = target.token();
        let target_ctx = target.ctx(&target_token);
        let message = refused(replay(&target_ctx, json!({"document": document})).await);
        assert!(
            message.contains("disagree with its premise edges"),
            "{case}: {message}"
        );
        let graph = Graph::load(target_ctx.runtime, target_ctx.token)
            .await
            .expect("graph");
        assert!(graph.of_type(FORM).is_empty(), "{case} wrote nothing");
    }
}

#[tokio::test]
async fn the_leaf_bound_counts_channel_leaves() {
    let when = |sizes: &[usize], field_leaf: bool| -> Value {
        let mut groups: Vec<Value> = sizes
            .iter()
            .map(|n| json!({"all": vec![json!({"channel": "paper"}); *n]}))
            .collect();
        if field_leaf {
            groups[0]["all"]
                .as_array_mut()
                .expect("all")
                .push(yes_leaf());
        }
        json!({"any": groups})
    };
    let rule = |when: Value| {
        json!({"text": "Many channel leaves.", "page": 1, "when": when,
               "enables": [{"item": "Witness"}]})
    };
    let mut over = [8usize; 16];
    over[15] = 9;
    for (case, premise, loads) in [
        ("128 channel leaves", when(&[8; 16], false), true),
        ("129 channel leaves", when(&over, false), false),
        (
            "128 channel leaves and a field leaf",
            when(&[8; 16], true),
            false,
        ),
    ] {
        let harness = Harness::new();
        let token = harness.token();
        let ctx = harness.ctx(&token);
        let result = load(&ctx, json!({"document": document(json!([rule(premise)]))})).await;
        if loads {
            result.expect(case);
            continue;
        }
        let before = export(&ctx, json!({})).await.expect("export");
        assert!(refused(result).contains("at most 128 leaves"), "{case}");
        assert_eq!(before["nodes"], json!([]), "{case} wrote nothing");
    }
}

#[tokio::test]
async fn a_learned_rule_with_a_channel_leaf_stays_in_learned_rules() {
    let harness = Harness::new();
    let token = harness.token();
    let ctx = harness.ctx(&token);
    let learned = json!({"text": "Paper filings usually carry a witness.", "origin": "learned",
        "evidence": ["filed copies reviewed"],
        "when": {"any": [{"all": [{"channel": "paper"}]}]},
        "enables": [{"item": "Witness"}]});
    load(
        &ctx,
        json!({"document": document(json!([learned.clone()]))}),
    )
    .await
    .expect("the revision loads");
    for channel in [Some("paper"), Some("portal"), None] {
        let reply = checked(&ctx, channel, None).await;
        let rules = reply["learned_rules"].as_array().expect("learned_rules");
        assert_eq!(rules.len(), 1, "{channel:?}: {reply}");
        assert_eq!(rules[0]["text"], text_of(&learned), "{reply}");
        assert_eq!(rules[0]["checked"], false, "{reply}");
        assert!(unchecked(&reply, &text_of(&learned)).is_none(), "{reply}");
    }
}
