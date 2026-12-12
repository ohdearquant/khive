//! A replay written in units (ADR-223 Amendment 3), one test per acceptance arm, one per kind
//! for the resume across a unit boundary, and the abandon of a replay in progress.

use super::super::replay_units;
use super::*;
use crate::handlers::read::export;
use crate::vocab::FORMS_REPLAY;
use replay_units::{derived_id, ReplayIds, ReplayLimits, Row, RowKind, Staged, MARKER_OPS};

const IN_PROGRESS: &str = "forms_replay_in_progress";
const DIVERGED: &str = "forms_replay_diverged";
const CONTENDED: &str = "forms_write_contended";
const NOT_IN_PROGRESS: &str = "forms_replay_not_in_progress";

/// A form whose export holds a node of each of the ten forms types, edges, and two log entries
/// each with its link.
fn every_kind() -> Value {
    json!({
        "form_id": "UNITS-1",
        "revision": "1",
        "title": "Every kind of node",
        "source": {"url": "https://forms.example/units-1.pdf", "sha256": "5".repeat(64)},
        "issuer": {"name": "Office of Example", "jurisdiction": "US"},
        "terms": {"kinds": ["party"], "roles": ["applicant"]},
        "subjects": [{"id": "applicant", "kind": "party", "role": "applicant"}],
        "fields": [
            {"name": "gate", "definition": "Whether the condition applies.", "value_type": "choice",
             "values": [{"name": "yes", "definition": "It applies."}, {"name": "no", "definition": "It does not apply."}]},
            {"name": "detail", "definition": "The supporting detail.", "value_type": "text"}
        ],
        "sections": [{"label": "Part A", "order": 1}],
        "items": [
            {"label": "Gate", "page": 1, "order": 1, "item_kind": "choice", "filled_by": "applicant", "about": "applicant", "section": "Part A", "field": "gate"},
            {"label": "Detail", "page": 1, "order": 2, "item_kind": "text", "filled_by": "applicant", "about": "applicant", "necessity": "optional", "section": "Part A", "field": "detail"}
        ],
        "rules": [
            {"text": "Give the detail if the condition applies.", "page": 1, "depends_on": [{"field": "gate", "value": "yes"}], "enables": [{"item": "Detail"}]}
        ]
    })
}

/// An item printed as `label` on UNITS-1, decided by forms.same to mean `detail`, which logs
/// the decision with its link.
async fn decided_line(ctx: &Ctx<'_>, label: &str, order: u32) {
    let added = add_item(
        ctx,
        json!({
            "form": "UNITS-1",
            "item": {"label": label, "page": 1, "order": order, "item_kind": "text", "filled_by": "applicant", "about": "applicant", "necessity": "optional"},
            "field": {"name": "detail", "definition": "The supporting detail.", "value_type": "text"}
        }),
    )
    .await
    .expect("the item is added");
    assert_eq!(added["status"], "match", "{added}");
    let item = added["item"]["id"].as_str().expect("item id").to_owned();
    same(ctx, json!({"item": item, "field": "detail"}))
        .await
        .expect("the item means detail");
}

/// The export of [`every_kind`] with two decisions logged.
async fn every_kind_export() -> Value {
    let source = Harness::new();
    let token = source.token();
    let ctx = source.ctx(&token);
    load(&ctx, json!({"document": every_kind()}))
        .await
        .expect("the form loads");
    decided_line(&ctx, "Further detail", 3).await;
    decided_line(&ctx, "Last detail", 4).await;
    let doc = export(&ctx, json!({})).await.expect("export");
    assert_eq!(doc["log"].as_array().map(Vec::len), Some(2), "{doc}");
    doc
}

fn object(doc: &Value) -> &Args {
    doc.as_object().expect("a document")
}

/// The rows a fresh replay of `doc` into the namespace stages, in unit order.
async fn staged(ctx: &Ctx<'_>, doc: &Value) -> Staged {
    let graph = Graph::load_written(ctx.runtime, ctx.token)
        .await
        .expect("graph");
    stage_replay(ctx.token, object(doc), &graph, &ReplayIds::Drawn).expect("the document stages")
}

/// Limits that cut `rows` into exactly `count` units.
fn cut_into(rows: &[Row], count: usize) -> ReplayLimits {
    let total: usize = rows.iter().map(|row| row.writes.staged()).sum();
    let capacity = (1..=total)
        .rev()
        .find(|capacity| replay_units::units(rows, *capacity).len() == count)
        .unwrap_or_else(|| panic!("no unit size cuts the document into {count} units"));
    ReplayLimits {
        unit_ops: capacity + MARKER_OPS,
        stop_after: None,
    }
}

fn stopping_after(limits: ReplayLimits, units: usize) -> ReplayLimits {
    ReplayLimits {
        stop_after: Some(units),
        ..limits
    }
}

async fn marker_of(ctx: &Ctx<'_>) -> Option<replay_units::Marker> {
    replay_units::marker(ctx).await.expect("marker read")
}

async fn node_count(ctx: &Ctx<'_>) -> usize {
    Graph::load_written(ctx.runtime, ctx.token)
        .await
        .expect("graph")
        .nodes()
        .count()
}

fn reason(error: &RuntimeError) -> String {
    refusal_reason(error).unwrap_or_else(|| error.to_string())
}

/// The namespace exports `doc` exactly and holds one node per node of it and no marker.
async fn holds_exactly(ctx: &Ctx<'_>, doc: &Value) {
    assert_eq!(export(ctx, json!({})).await.expect("export"), *doc);
    assert_eq!(
        node_count(ctx).await,
        doc["nodes"].as_array().expect("nodes").len()
    );
    assert!(marker_of(ctx).await.is_none(), "the marker is gone");
}

/// Arm 1: a document of three units replays in three writes and leaves no marker.
#[tokio::test(flavor = "multi_thread")]
async fn a_document_of_three_units_replays_in_three_writes() {
    let doc = every_kind_export().await;
    let harness = Harness::new();
    let token = harness.token();
    let ctx = harness.ctx(&token);
    let limits = cut_into(&staged(&ctx, &doc).await.rows, 3);

    let reply = replay_within(&ctx, json!({"document": doc.clone()}), limits)
        .await
        .expect("the replay writes");
    assert_eq!(reply["replayed"], true, "{reply}");
    assert_eq!(reply["units"], 3, "{reply}");
    assert_eq!(
        reply["counts"]["nodes"],
        doc["nodes"].as_array().expect("nodes").len()
    );
    holds_exactly(&ctx, &doc).await;
}

/// Arm 2: stopped after unit one, the marker reads one of three, every forms verb but replay
/// refuses and names the replay, a replay of another document refuses, and a second run of the
/// same document writes units two and three and no row twice.
#[tokio::test(flavor = "multi_thread")]
async fn a_stopped_replay_refuses_every_other_verb_and_is_finished_by_a_second_run() {
    let doc = every_kind_export().await;
    let other = exported(document()).await;
    let harness = Harness::new();
    let token = harness.token();
    let ctx = harness.ctx(&token);
    let limits = cut_into(&staged(&ctx, &doc).await.rows, 3);
    let digest = replay_units::digest(object(&doc)).expect("digest");

    let stopped = replay_within(
        &ctx,
        json!({"document": doc.clone()}),
        stopping_after(limits, 1),
    )
    .await
    .expect("unit one is written");
    assert_eq!(
        stopped,
        json!({"replayed": false, "digest": digest, "units": 3, "written": 1, "warnings": []})
    );
    let held = marker_of(&ctx).await.expect("a marker");
    assert_eq!(held.written(), 1);
    let entity = ctx
        .runtime
        .get_entity(ctx.token, held.replay_id())
        .await
        .expect("the marker entity");
    assert_eq!(entity.entity_type.as_deref(), Some(FORMS_REPLAY));
    let properties = crate::store::props(&entity);
    assert_eq!(properties["units"], 3);
    assert_eq!(properties["written"], 1);
    assert_eq!(properties["state"], "replaying");
    assert_eq!(properties["digest"], digest.as_str());
    let written_so_far = node_count(&ctx).await;
    assert!(written_so_far > 0);

    for (verb, args) in [
        ("forms.neighbourhood", json!({"node": "form:UNITS-1@1"})),
        ("forms.lint", json!({})),
        ("forms.export", json!({})),
        ("forms.terms", json!({})),
        ("forms.subjects", json!({"form": "UNITS-1"})),
        ("forms.check", json!({"forms": ["UNITS-1"]})),
        ("forms.resolve", json!({"text": "gate"})),
        ("forms.fields", json!({"text": "gate"})),
        (
            "forms.load",
            json!({"document": other_form("UNITS-2", &json!({}))}),
        ),
        (
            "forms.add_item",
            json!({"form": "UNITS-1", "item": {"label": "More", "page": 1, "order": 9, "item_kind": "text", "filled_by": "applicant", "about": "applicant"}}),
        ),
    ] {
        let refused = harness.registry.dispatch(verb, args).await.expect_err(verb);
        assert_eq!(reason(&refused), IN_PROGRESS, "{verb}: {refused}");
        assert!(refused.to_string().contains(&digest), "{verb}: {refused}");
        assert!(
            refused.to_string().contains("1 of 3 units"),
            "{verb}: {refused}"
        );
    }
    let refused = replay(&ctx, json!({"document": other}))
        .await
        .expect_err("another document");
    assert_eq!(reason(&refused), IN_PROGRESS, "{refused}");
    assert_eq!(
        node_count(&ctx).await,
        written_so_far,
        "the refusals wrote nothing"
    );

    let finished = replay_within(&ctx, json!({"document": doc.clone()}), limits)
        .await
        .expect("the second run finishes");
    assert_eq!(finished["replayed"], true, "{finished}");
    assert_eq!(finished["units"], 3, "{finished}");
    holds_exactly(&ctx, &doc).await;
}

/// Arm 3: a document whose first unit ends after the first row of `kind` (a forms type, `edge` or
/// `log`) and before a row that refers to it, stopped after that unit, is finished by a second
/// run. The unit holds the rows up to that one, and at least the largest row, since no row may
/// be larger than a unit; for every kind but the document type that is exactly the rows up to
/// that one.
async fn resumes_after_the_first(kind: &str) {
    let doc = every_kind_export().await;
    let harness = Harness::new();
    let token = harness.token();
    let ctx = harness.ctx(&token);
    let rows = staged(&ctx, &doc).await.rows;
    let index = rows
        .iter()
        .position(|row| match &row.ids[0].1 {
            RowKind::Node(entity_type) => entity_type == kind,
            RowKind::Edge => kind == "edge",
            RowKind::Note => kind == "log",
        })
        .unwrap_or_else(|| panic!("the document holds a row of {kind}"));
    let prefix: usize = rows[..=index].iter().map(|row| row.writes.staged()).sum();
    let largest = rows
        .iter()
        .map(|row| row.writes.staged())
        .max()
        .expect("rows");
    let capacity = prefix.max(largest);
    let cut = replay_units::units(&rows, capacity);
    let first = cut[0].end;
    assert_eq!(cut[0].start, 0, "{kind}");
    assert!(first > index, "{kind}: unit one holds the row");
    if kind != DOCUMENT_TYPE {
        assert_eq!(first, index + 1, "{kind}: unit one ends just after the row");
    }
    assert!(cut.len() >= 2, "{kind}: a later unit follows");
    let nodes = doc["nodes"].as_array().expect("nodes");
    // Rows are the nodes in order, then the edges, then the log.
    let edge_row = |position: usize| nodes.len() + position;
    match kind {
        "edge" => {}
        "log" => assert!(rows[index].ids.len() >= 2, "the log entry carries its link"),
        _ => {
            // A row of a later unit refers to the node: an edge of the document names it.
            let key = &nodes[index]["key"];
            let referred = doc["edges"]
                .as_array()
                .expect("edges")
                .iter()
                .enumerate()
                .filter(|(_, edge)| edge["source"] == *key || edge["target"] == *key)
                .collect::<Vec<_>>();
            if kind == FORM_TERM {
                // No edge names a term: a subject names it by its canonical name, which needs no
                // id from the unit that wrote the term. Nodes are listed by key, so the
                // subjects come before the terms.
                let name = nodes[index]["name"].as_str().expect("a term name");
                assert!(referred.is_empty(), "{kind}: no edge names {key}");
                assert!(
                    nodes.iter().any(|node| node["type"] == FORM_SUBJECT
                        && node["properties"].to_string().contains(name)),
                    "{kind}: a subject names {name}"
                );
            } else {
                assert!(
                    referred
                        .iter()
                        .any(|(position, _)| edge_row(*position) >= first),
                    "{kind}: an edge naming {key} is in a later unit"
                );
            }
            if kind == FIELD_VALUE {
                assert!(
                    referred
                        .iter()
                        .any(|(position, edge)| edge["relation"] == "contains"
                            && edge["target"] == *key
                            && edge_row(*position) >= first),
                    "the value's contains edge is in a later unit"
                );
            }
        }
    }
    let limits = ReplayLimits {
        unit_ops: capacity + MARKER_OPS,
        stop_after: None,
    };

    let stopped = replay_within(
        &ctx,
        json!({"document": doc.clone()}),
        stopping_after(limits, 1),
    )
    .await
    .expect("unit one is written");
    assert_eq!(stopped["replayed"], false, "{kind}: {stopped}");
    assert_eq!(stopped["written"], 1, "{kind}: {stopped}");
    let finished = replay_within(&ctx, json!({"document": doc.clone()}), limits)
        .await
        .unwrap_or_else(|error| panic!("{kind}: the second run finishes: {error}"));
    assert_eq!(finished["replayed"], true, "{kind}: {finished}");
    assert_eq!(finished["units"], cut.len(), "{kind}: {finished}");
    holds_exactly(&ctx, &doc).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_replay_resumes_after_an_issuer() {
    resumes_after_the_first(FORM_ISSUER).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_replay_resumes_after_a_form() {
    resumes_after_the_first(FORM).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_replay_resumes_after_a_section() {
    resumes_after_the_first(FORM_SECTION).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_replay_resumes_after_an_item() {
    resumes_after_the_first(FORM_ITEM).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_replay_resumes_after_a_field() {
    resumes_after_the_first(FIELD).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_replay_resumes_after_a_field_value_before_its_contains_edge() {
    resumes_after_the_first(FIELD_VALUE).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_replay_resumes_after_a_rule() {
    resumes_after_the_first(FORM_RULE).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_replay_resumes_after_a_subject() {
    resumes_after_the_first(FORM_SUBJECT).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_replay_resumes_after_a_term() {
    resumes_after_the_first(FORM_TERM).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_replay_resumes_after_a_document_type() {
    resumes_after_the_first(DOCUMENT_TYPE).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_replay_resumes_after_an_edge() {
    resumes_after_the_first("edge").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_replay_resumes_after_a_log_entry_and_its_link() {
    resumes_after_the_first("log").await;
}

/// Arm 4: stopped after unit one, one node of unit one deleted through the kg pack: the second
/// run refuses `forms_replay_diverged` and writes nothing.
#[tokio::test(flavor = "multi_thread")]
async fn a_replay_whose_written_unit_lost_a_node_diverges() {
    let doc = every_kind_export().await;
    let harness = Harness::new();
    let token = harness.token();
    let ctx = harness.ctx(&token);
    let limits = cut_into(&staged(&ctx, &doc).await.rows, 3);
    replay_within(
        &ctx,
        json!({"document": doc.clone()}),
        stopping_after(limits, 1),
    )
    .await
    .expect("unit one is written");
    let replay = marker_of(&ctx).await.expect("a marker").replay_id();
    let first = doc["nodes"][0]["key"].as_str().expect("a key");
    let node = derived_id(replay, &format!("node:{first}"));
    ctx.runtime
        .get_entity(ctx.token, node)
        .await
        .expect("unit one wrote the node under its derived id");
    harness
        .registry
        .dispatch("delete", json!({"id": node.to_string()}))
        .await
        .expect("the kg pack deletes the node");
    let before = node_count(&ctx).await;

    let refused = replay_within(&ctx, json!({"document": doc.clone()}), limits)
        .await
        .expect_err("a node of unit one is missing");
    assert_eq!(reason(&refused), DIVERGED, "{refused}");
    assert!(
        refused.to_string().contains("a node of unit 1"),
        "{refused}"
    );
    assert_eq!(node_count(&ctx).await, before, "nothing was written");
    assert_eq!(marker_of(&ctx).await.expect("a marker").written(), 1);
}

/// `value` with every object's members in the reverse order.
fn reversed(value: &Value) -> Value {
    match value {
        Value::Object(members) => Value::Object(
            members
                .iter()
                .rev()
                .map(|(name, member)| (name.clone(), reversed(member)))
                .collect(),
        ),
        Value::Array(items) => Value::Array(items.iter().map(reversed).collect()),
        other => other.clone(),
    }
}

/// Arm 6: the same document with its members in another order has the same digest and resumes
/// the same replay; a document that differs in one value has another digest.
#[tokio::test(flavor = "multi_thread")]
async fn a_document_in_another_member_order_resumes_the_same_replay() {
    let doc = every_kind_export().await;
    // serde_json keeps object members sorted here (no preserve_order in the workspace), so the
    // reordered value parses back to the same map. The digest is over canonical bytes, which
    // sort members whatever order a caller's JSON gives them.
    let reordered: Value =
        serde_json::from_str(&reversed(&doc).to_string()).expect("the reordered text parses");
    let digest = replay_units::digest(object(&doc)).expect("digest");
    assert_eq!(
        replay_units::digest(object(&reordered)).expect("digest"),
        digest
    );
    let mut changed = doc.clone();
    changed["nodes"][0]["name"] = json!("another name");
    assert_ne!(
        replay_units::digest(object(&changed)).expect("digest"),
        digest
    );

    let harness = Harness::new();
    let token = harness.token();
    let ctx = harness.ctx(&token);
    let limits = cut_into(&staged(&ctx, &doc).await.rows, 3);
    replay_within(
        &ctx,
        json!({"document": doc.clone()}),
        stopping_after(limits, 1),
    )
    .await
    .expect("unit one is written");
    let refused = replay_within(&ctx, json!({"document": changed}), limits)
        .await
        .expect_err("another document");
    assert_eq!(reason(&refused), IN_PROGRESS, "{refused}");
    let finished = replay_within(&ctx, json!({"document": reordered}), limits)
        .await
        .expect("the reordered document resumes the replay");
    assert_eq!(finished["replayed"], true, "{finished}");
    holds_exactly(&ctx, &doc).await;
}

/// Arm 7: a document of one unit writes no marker and replays as before, and the holds-fields
/// refusal stands for a replay of one unit and of several.
#[tokio::test(flavor = "multi_thread")]
async fn a_document_of_one_unit_replays_as_one_write_without_a_marker() {
    let doc = every_kind_export().await;
    let harness = Harness::new();
    let token = harness.token();
    let ctx = harness.ctx(&token);
    let limits = cut_into(&staged(&ctx, &doc).await.rows, 3);
    let reply = replay(&ctx, json!({"document": doc.clone()}))
        .await
        .expect("the replay writes");
    assert_eq!(reply["replayed"], true, "{reply}");
    assert!(reply.get("units").is_none(), "{reply}");
    holds_exactly(&ctx, &doc).await;

    let target = Harness::new();
    let token = target.token();
    let ctx = target.ctx(&token);
    load(
        &ctx,
        json!({"document": other_form("UNITS-OTHER", &json!({}))}),
    )
    .await
    .expect("a form with a field loads");
    let before = node_count(&ctx).await;
    for limits in [ReplayLimits::default(), limits] {
        let refused = replay_within(&ctx, json!({"document": doc.clone()}), limits)
            .await
            .expect_err("the namespace holds a field");
        assert!(
            refused
                .to_string()
                .contains("replay_namespace_holds_fields"),
            "{refused}"
        );
        assert_eq!(node_count(&ctx).await, before);
        assert!(marker_of(&ctx).await.is_none());
    }
}

/// Arm 8, the two orders a lost unit can take: a run that read the marker before another run
/// wrote unit two is refused as a lost write, at its check or at the marker's guard, and writes
/// nothing; a later run finishes the replay.
#[tokio::test(flavor = "multi_thread")]
async fn a_run_that_loses_a_unit_to_another_run_writes_nothing() {
    let doc = every_kind_export().await;
    let harness = Harness::new();
    let token = harness.token();
    let ctx = harness.ctx(&token);
    let limits = cut_into(&staged(&ctx, &doc).await.rows, 3);
    let digest = replay_units::digest(object(&doc)).expect("digest");
    replay_within(
        &ctx,
        json!({"document": doc.clone()}),
        stopping_after(limits, 1),
    )
    .await
    .expect("unit one is written");
    let replay = marker_of(&ctx).await.expect("a marker").replay_id();
    let graph = Graph::load_written(ctx.runtime, ctx.token)
        .await
        .expect("graph");
    let checking = stage_replay(ctx.token, object(&doc), &graph, &ReplayIds::Derived(replay))
        .expect("the document stages");
    let checked = stage_replay(ctx.token, object(&doc), &graph, &ReplayIds::Derived(replay))
        .expect("the document stages");

    let moved = replay_within(
        &ctx,
        json!({"document": doc.clone()}),
        stopping_after(limits, 2),
    )
    .await
    .expect("another run writes unit two");
    assert_eq!(moved["written"], 2, "{moved}");
    let before = node_count(&ctx).await;

    let lost = replay_units::resume(&ctx, checking, &digest, replay, 1, limits)
        .await
        .expect_err("the check finds unit two written");
    assert_eq!(reason(&lost), CONTENDED, "{lost}");
    let lost = replay_units::write_units(&ctx, checked, &digest, replay, 1, limits)
        .await
        .expect_err("the marker counts two units");
    assert_eq!(reason(&lost), CONTENDED, "{lost}");
    assert_eq!(node_count(&ctx).await, before, "neither wrote a row");
    assert_eq!(marker_of(&ctx).await.expect("a marker").written(), 2);

    let finished = replay_within(&ctx, json!({"document": doc.clone()}), limits)
        .await
        .expect("a later run finishes");
    assert_eq!(finished["replayed"], true, "{finished}");
    holds_exactly(&ctx, &doc).await;
}

/// Arm 8, run at once: two runs of the same stopped replay. No unit is written twice; each run
/// finishes the replay or ends refused as a lost write, unless it began after the other had
/// finished, when the document is already present; the namespace then equals the document.
#[tokio::test(flavor = "multi_thread")]
async fn two_runs_of_one_replay_at_once_write_no_unit_twice() {
    let doc = every_kind_export().await;
    let harness = Harness::new();
    let token = harness.token();
    let ctx = harness.ctx(&token);
    let limits = cut_into(&staged(&ctx, &doc).await.rows, 4);
    replay_within(
        &ctx,
        json!({"document": doc.clone()}),
        stopping_after(limits, 1),
    )
    .await
    .expect("unit one is written");

    let request = json!({"document": doc.clone()});
    let (first, second) = tokio::join!(
        replay_within(&ctx, request.clone(), limits),
        replay_within(&ctx, request.clone(), limits)
    );
    let finished = [&first, &second]
        .iter()
        .filter(|run| run.as_ref().is_ok_and(|reply| reply["replayed"] == true))
        .count();
    assert!(finished >= 1, "{first:?} {second:?}");
    for run in [&first, &second] {
        if let Err(error) = run {
            let after_finish = finished == 1 && error.to_string().contains("already present");
            assert!(reason(error) == CONTENDED || after_finish, "{error}");
        }
    }
    holds_exactly(&ctx, &doc).await;
}

/// Two replays of different documents that both read a namespace with no marker: the first unit
/// of the second loses the namespace's replay key and writes nothing, and the namespace holds one
/// marker, the first replay's.
#[tokio::test(flavor = "multi_thread")]
async fn a_second_replay_started_at_once_loses_its_first_unit() {
    let doc = every_kind_export().await;
    let other = exported(document()).await;
    let harness = Harness::new();
    let token = harness.token();
    let ctx = harness.ctx(&token);
    let empty = Graph::load_written(ctx.runtime, ctx.token)
        .await
        .expect("graph");
    let second = Uuid::new_v4();
    let racing = stage_replay(
        ctx.token,
        object(&other),
        &empty,
        &ReplayIds::Derived(second),
    )
    .expect("the other document stages");
    let racing_limits = cut_into(&racing.rows, 2);
    let racing_digest = replay_units::digest(object(&other)).expect("digest");
    let limits = cut_into(&staged(&ctx, &doc).await.rows, 3);
    let digest = replay_units::digest(object(&doc)).expect("digest");
    replay_within(
        &ctx,
        json!({"document": doc.clone()}),
        stopping_after(limits, 1),
    )
    .await
    .expect("unit one of the first replay is written");
    let before = node_count(&ctx).await;

    let lost = replay_units::write_units(&ctx, racing, &racing_digest, second, 0, racing_limits)
        .await
        .expect_err("the namespace holds a replay");
    assert_eq!(reason(&lost), CONTENDED, "{lost}");
    assert!(lost.to_string().contains("forms/replay"), "{lost}");
    assert_eq!(node_count(&ctx).await, before, "nothing was written");
    let held = marker_of(&ctx).await.expect("one marker");
    assert!(held.resumes(&digest), "the marker is the first replay's");
    assert_eq!(held.written(), 1);
    assert!(
        ctx.runtime.get_entity(ctx.token, second).await.is_err(),
        "no second marker"
    );
}

/// A load that passed the replay check and read the graph before unit one cannot write
/// after that unit commits. The replay can still finish with exactly its own rows.
#[tokio::test(flavor = "multi_thread")]
async fn a_load_started_before_unit_one_cannot_write_after_it() {
    let doc = every_kind_export().await;
    let harness = Harness::new();
    let token = harness.token();
    let ctx = harness.ctx(&token);
    let limits = cut_into(&staged(&ctx, &doc).await.rows, 3);

    replay_units::refuse_while_replaying(&ctx)
        .await
        .expect("the load passes the replay check");
    let stale = Graph::load(ctx.runtime, ctx.token).await.expect("graph");
    let load_document = other_form("UNITS-2", &json!({}));
    assert!(stale.form_by_key("form:UNITS-2@1").is_none());

    replay_within(
        &ctx,
        json!({"document": doc.clone()}),
        stopping_after(limits, 1),
    )
    .await
    .expect("unit one is written");
    let before = node_count(&ctx).await;
    let marker = marker_of(&ctx).await.expect("a marker");

    let refused = load_from(&ctx, json!({"document": load_document}), stale)
        .await
        .expect_err("the load cannot write while the replay is in progress");
    assert_eq!(reason(&refused), IN_PROGRESS, "{refused}");
    assert_eq!(node_count(&ctx).await, before, "the load wrote nothing");
    let held = marker_of(&ctx).await.expect("the marker remains");
    assert_eq!(held.replay_id(), marker.replay_id());
    assert_eq!(held.written(), 1);

    let finished = replay_within(&ctx, json!({"document": doc.clone()}), limits)
        .await
        .expect("the replay finishes");
    assert_eq!(finished["replayed"], true, "{finished}");
    holds_exactly(&ctx, &doc).await;
}

/// Writes that read an existing form before unit one also stop at the replay marker.
#[tokio::test(flavor = "multi_thread")]
async fn writes_started_before_unit_one_cannot_change_an_existing_form() {
    let source = Harness::new();
    let source_token = source.token();
    let source_ctx = source.ctx(&source_token);
    load(
        &source_ctx,
        json!({"document": {
            "form_id": "SECTIONS-1", "revision": "1", "title": "Sections",
            "source": {"url": "https://forms.example/sections-1.pdf", "sha256": "6".repeat(64)},
            "sections": [
                {"label": "Part A", "order": 1}, {"label": "Part B", "order": 2},
                {"label": "Part C", "order": 3}, {"label": "Part D", "order": 4},
                {"label": "Part E", "order": 5}, {"label": "Part F", "order": 6}
            ]
        }}),
    )
    .await
    .expect("the form loads");
    let doc = export(&source_ctx, json!({})).await.expect("export");
    let harness = Harness::new();
    let token = harness.token();
    let ctx = harness.ctx(&token);
    seeded(&ctx).await;
    let same_item = unbound_item(&ctx, "Payee name", 2, "holder name").await;
    let split_item = unbound_item(&ctx, "Beneficiary name", 3, "holder name").await;
    let limits = cut_into(&staged(&ctx, &doc).await.rows, 3);

    replay_units::refuse_while_replaying(&ctx)
        .await
        .expect("the writes pass the replay check");
    let load_graph = Graph::load(ctx.runtime, ctx.token).await.expect("graph");
    let add_graph = Graph::load(ctx.runtime, ctx.token).await.expect("graph");
    let same_graph = Graph::load(ctx.runtime, ctx.token).await.expect("graph");
    let split_graph = Graph::load(ctx.runtime, ctx.token).await.expect("graph");

    replay_within(
        &ctx,
        json!({"document": doc.clone()}),
        stopping_after(limits, 1),
    )
    .await
    .expect("unit one is written");
    let before = export(&ctx, json!({})).await.expect("export");

    let load = load_from(&ctx, json!({"document": document()}), load_graph).await;
    let add = add_item_from(
        &ctx,
        json!({
            "form": "RACE-1",
            "item": {"label": "Another name", "page": 1, "order": 4, "item_kind": "text", "filled_by": "customer"},
            "field": {"name": "holder name", "definition": "Name of the account holder.", "value_type": "text"}
        }),
        add_graph,
    )
    .await;
    let same = same_from(
        &ctx,
        json!({"item": same_item, "field": "holder name"}),
        same_graph,
    )
    .await;
    let split = split_from(
        &ctx,
        json!({
            "field": "holder name", "item": split_item, "existing_name": "account holder name",
            "new_name": "beneficiary name", "new_definition": "Name of the person the account pays."
        }),
        split_graph,
    )
    .await;
    for (verb, result) in [
        ("forms.load", load),
        ("forms.add_item", add),
        ("forms.same", same),
        ("forms.split", split),
    ] {
        let refused = result.expect_err(verb);
        assert_eq!(reason(&refused), IN_PROGRESS, "{verb}: {refused}");
    }
    assert_eq!(export(&ctx, json!({})).await.expect("export"), before);
    assert_eq!(
        marker_of(&ctx).await.expect("the marker remains").written(),
        1
    );

    let finished = replay_within(&ctx, json!({"document": doc}), limits)
        .await
        .expect("the replay finishes");
    assert_eq!(finished["replayed"], true, "{finished}");
    assert!(marker_of(&ctx).await.is_none());
}

/// A row that stages more operations than one unit holds beside the marker refuses the whole
/// document before the first write.
#[tokio::test(flavor = "multi_thread")]
async fn a_row_larger_than_a_unit_is_refused_before_any_write() {
    let doc = every_kind_export().await;
    let harness = Harness::new();
    let token = harness.token();
    let ctx = harness.ctx(&token);
    let rows = staged(&ctx, &doc).await.rows;
    let largest = rows
        .iter()
        .map(|row| row.writes.staged())
        .max()
        .expect("rows");
    assert!(largest > 1, "{largest}");
    let limits = ReplayLimits {
        unit_ops: largest - 1 + MARKER_OPS,
        stop_after: None,
    };
    assert!(replay_units::units(&rows, limits.unit_capacity()).len() > 1);

    let refused = replay_within(&ctx, json!({"document": doc.clone()}), limits)
        .await
        .expect_err("a row is larger than a unit");
    assert_eq!(reason(&refused), "forms_replay_row_too_large", "{refused}");
    assert_eq!(node_count(&ctx).await, 0, "nothing was written");
    assert!(marker_of(&ctx).await.is_none());
}

/// The export of an empty namespace: what an abandoned replay leaves.
async fn empty_export(ctx: &Ctx<'_>) -> Value {
    let before = export(ctx, json!({})).await.expect("export");
    assert_eq!(node_count(ctx).await, 0);
    before
}

/// The namespace exports `before` again, holds no node and no marker, and the derived id of the
/// document's first node is gone from the store.
async fn holds_as_before(ctx: &Ctx<'_>, before: &Value, doc: &Value, replay: Uuid) {
    assert_eq!(export(ctx, json!({})).await.expect("export"), *before);
    assert_eq!(node_count(ctx).await, 0);
    assert!(marker_of(ctx).await.is_none(), "the marker is gone");
    let first = doc["nodes"][0]["key"].as_str().expect("a key");
    let node = derived_id(replay, &format!("node:{first}"));
    assert!(
        ctx.runtime.get_entity(ctx.token, node).await.is_err(),
        "the node unit one wrote is deleted"
    );
}

/// Arm 5: stopped after unit one, `abandon: true` with the same document leaves the namespace
/// as it was before the replay, with no marker, and a load of the form then succeeds.
#[tokio::test(flavor = "multi_thread")]
async fn an_abandoned_replay_leaves_the_namespace_as_before() {
    let doc = every_kind_export().await;
    let harness = Harness::new();
    let token = harness.token();
    let ctx = harness.ctx(&token);
    let before = empty_export(&ctx).await;
    let limits = cut_into(&staged(&ctx, &doc).await.rows, 3);
    let digest = replay_units::digest(object(&doc)).expect("digest");
    replay_within(
        &ctx,
        json!({"document": doc.clone()}),
        stopping_after(limits, 1),
    )
    .await
    .expect("unit one is written");
    let replay = marker_of(&ctx).await.expect("a marker").replay_id();
    assert!(node_count(&ctx).await > 0);

    let reply = replay_within(
        &ctx,
        json!({"document": doc.clone(), "abandon": true}),
        limits,
    )
    .await
    .expect("the replay is abandoned");
    assert_eq!(
        reply,
        json!({"abandoned": true, "digest": digest, "units": 3, "warnings": []})
    );
    holds_as_before(&ctx, &before, &doc, replay).await;
    load(&ctx, json!({"document": every_kind()}))
        .await
        .expect("the form loads, its keys free again");
}

/// The keys read for each removed unit do not grow with unrelated held keys.
#[tokio::test(flavor = "multi_thread")]
async fn abandon_reads_only_the_keys_of_each_removed_unit() {
    async fn measured(doc: &Value, unrelated_keys: usize) -> Vec<usize> {
        let harness = Harness::new();
        let token = harness.token();
        let ctx = harness.ctx(&token);
        let unrelated = harness
            .registry
            .dispatch(
                "create",
                json!({"kind": "concept", "name": "Unrelated", "key": "unrelated/base", "skip_dedup_check": true}),
            )
            .await
            .expect("an unrelated keyed entity");
        if unrelated_keys > 0 {
            let inserted = ctx
                .runtime
                .sql()
                .writer()
                .await
                .expect("writer")
                .execute(khive_storage::SqlStatement::new(
                    "WITH RECURSIVE n(value) AS (SELECT 1 UNION ALL SELECT value + 1 FROM n WHERE value < ?3) \
                     INSERT INTO entity_keys(namespace, kind, key, entity_id, created_at) \
                     SELECT ?1, 'concept', 'unrelated/' || value, ?2, 0 FROM n",
                    vec![
                        khive_storage::SqlValue::Text(token.namespace().as_str().to_owned()),
                        khive_storage::SqlValue::Text(unrelated["id"].as_str().unwrap().to_owned()),
                        khive_storage::SqlValue::Integer(unrelated_keys as i64),
                    ],
                ))
                .await
                .expect("unrelated keys are held");
            assert_eq!(inserted as usize, unrelated_keys);
        }

        let rows = staged(&ctx, doc).await.rows;
        let total: usize = rows.iter().map(|row| row.writes.staged()).sum();
        let largest = rows.iter().map(|row| row.writes.staged()).max().unwrap();
        let capacity = (largest..=total)
            .rev()
            .find(|capacity| {
                let units = replay_units::units(&rows, *capacity);
                units.len() >= 3
                    && units[..2].iter().all(|unit| {
                        rows[unit.clone()].iter().any(|row| {
                            row.writes.staged() > 1
                                && row
                                    .ids
                                    .iter()
                                    .any(|(_, kind)| matches!(kind, RowKind::Node(_)))
                        })
                    })
            })
            .expect("the first two units contain keyed nodes");
        let limits = ReplayLimits {
            unit_ops: capacity + MARKER_OPS,
            stop_after: None,
        };
        let stopped = replay_within(
            &ctx,
            json!({"document": doc.clone()}),
            stopping_after(limits, 2),
        )
        .await
        .expect("two units are written");
        assert_eq!(stopped["written"], 2, "{stopped}");
        let held_before = ctx.runtime.held_entity_keys(&token).await.unwrap().len();
        assert!(held_before > unrelated_keys);

        replay_units::REMOVAL_KEY_ROWS
            .scope(std::cell::RefCell::new(Vec::new()), async {
                let reply = replay_within(
                    &ctx,
                    json!({"document": doc.clone(), "abandon": true}),
                    limits,
                )
                .await
                .expect("the replay is abandoned");
                assert_eq!(reply["abandoned"], true, "{reply}");
                replay_units::REMOVAL_KEY_ROWS.with(|counts| counts.borrow().clone())
            })
            .await
    }

    let doc = every_kind_export().await;
    let small = measured(&doc, 0).await;
    let large = measured(&doc, 100).await;
    assert_eq!(small.len(), 2, "one read for each removed unit");
    assert!(small.iter().all(|count| *count > 0), "{small:?}");
    assert_eq!(
        small, large,
        "unrelated keys must not add rows to either read"
    );
}

/// Arm 5, stopped halfway: an abandon stopped after one of two units leaves the marker
/// abandoning, a replay of the document without `abandon` and every other forms verb refuse in
/// between, and the same call finishes the abandon; the document then replays afresh.
#[tokio::test(flavor = "multi_thread")]
async fn a_stopped_abandon_is_finished_by_the_same_call() {
    let doc = every_kind_export().await;
    let harness = Harness::new();
    let token = harness.token();
    let ctx = harness.ctx(&token);
    let before = empty_export(&ctx).await;
    let limits = cut_into(&staged(&ctx, &doc).await.rows, 3);
    let digest = replay_units::digest(object(&doc)).expect("digest");
    replay_within(
        &ctx,
        json!({"document": doc.clone()}),
        stopping_after(limits, 2),
    )
    .await
    .expect("units one and two are written");
    let replay = marker_of(&ctx).await.expect("a marker").replay_id();
    let two_units = node_count(&ctx).await;

    let stopped = replay_within(
        &ctx,
        json!({"document": doc.clone(), "abandon": true}),
        stopping_after(limits, 1),
    )
    .await
    .expect("unit two is removed");
    assert_eq!(
        stopped,
        json!({"abandoned": false, "digest": digest, "units": 3, "written": 1, "warnings": []})
    );
    let entity = ctx
        .runtime
        .get_entity(ctx.token, replay)
        .await
        .expect("the marker entity");
    let properties = crate::store::props(&entity);
    assert_eq!(properties["state"], "abandoning");
    assert_eq!(properties["written"], 1);
    assert_eq!(properties["units"], 3);
    let one_unit = node_count(&ctx).await;
    assert!(
        0 < one_unit && one_unit <= two_units,
        "{one_unit} {two_units}"
    );

    let refused = replay_within(&ctx, json!({"document": doc.clone()}), limits)
        .await
        .expect_err("a replay waits for the abandon");
    assert_eq!(reason(&refused), IN_PROGRESS, "{refused}");
    assert!(refused.to_string().contains("abandoning"), "{refused}");
    let refused = harness
        .registry
        .dispatch("forms.export", json!({}))
        .await
        .expect_err("a read waits for the abandon");
    assert_eq!(reason(&refused), IN_PROGRESS, "{refused}");
    assert_eq!(
        node_count(&ctx).await,
        one_unit,
        "the refusals wrote nothing"
    );

    let finished = replay_within(
        &ctx,
        json!({"document": doc.clone(), "abandon": true}),
        limits,
    )
    .await
    .expect("the same call finishes the abandon");
    assert_eq!(finished["abandoned"], true, "{finished}");
    holds_as_before(&ctx, &before, &doc, replay).await;
    let replayed = replay_within(&ctx, json!({"document": doc.clone()}), limits)
        .await
        .expect("the document replays afresh");
    assert_eq!(replayed["replayed"], true, "{replayed}");
    holds_exactly(&ctx, &doc).await;
}

/// How the keys of a node of unit one are changed by hand before the abandon.
#[derive(Clone, Copy)]
enum HandKeys {
    /// One key the node holds is removed from the store.
    Removed,
    /// A keyed concept is merged into the node through the kg pack, which moves its key there.
    Added,
}

/// Stopped after unit one, the keys of a node of unit one changed by hand: `abandon: true` with
/// the same document still finishes, and the namespace exports as it did before the replay.
async fn abandons_after_hand_changed_keys(change: HandKeys) {
    let doc = every_kind_export().await;
    let harness = Harness::new();
    let token = harness.token();
    let ctx = harness.ctx(&token);
    let before = empty_export(&ctx).await;
    let limits = cut_into(&staged(&ctx, &doc).await.rows, 3);
    replay_within(
        &ctx,
        json!({"document": doc.clone()}),
        stopping_after(limits, 1),
    )
    .await
    .expect("unit one is written");
    let replay = marker_of(&ctx).await.expect("a marker").replay_id();
    let held = ctx
        .runtime
        .held_entity_keys(ctx.token)
        .await
        .expect("held keys");
    let node = held
        .into_iter()
        .find(|held| held.entity_id != replay)
        .expect("a node of unit one holds a key");
    match change {
        HandKeys::Removed => {
            let removed = ctx
                .runtime
                .sql()
                .writer()
                .await
                .expect("writer")
                .execute(khive_storage::SqlStatement::new(
                    "DELETE FROM entity_keys WHERE namespace = ?1 AND entity_id = ?2 \
                     AND key = ?3 AND released_at IS NULL",
                    vec![
                        khive_storage::SqlValue::Text(ctx.token.namespace().as_str().to_owned()),
                        khive_storage::SqlValue::Text(node.entity_id.to_string()),
                        khive_storage::SqlValue::Text(node.key.clone()),
                    ],
                ))
                .await
                .expect("the key row is removed");
            assert_eq!(removed, 1);
        }
        HandKeys::Added => {
            let created = harness
                .registry
                .dispatch(
                    "create",
                    json!({"kind": "concept", "name": "Added by hand", "key": "hand/added", "skip_dedup_check": true}),
                )
                .await
                .expect("the kg pack creates a keyed concept");
            let from = created["id"].as_str().expect("an id").to_owned();
            harness
                .registry
                .dispatch(
                    "merge",
                    json!({"kind": "entity", "into_id": node.entity_id.to_string(), "from_id": from, "force": true}),
                )
                .await
                .expect("the kg pack merges the concept into the node");
        }
    }
    let now: Vec<String> = ctx
        .runtime
        .held_entity_keys(ctx.token)
        .await
        .expect("held keys")
        .into_iter()
        .filter(|held| held.entity_id == node.entity_id)
        .map(|held| held.key)
        .collect();
    match change {
        HandKeys::Removed => assert!(!now.contains(&node.key), "{now:?}"),
        HandKeys::Added => assert!(now.iter().any(|key| key == "hand/added"), "{now:?}"),
    }

    let reply = replay_within(
        &ctx,
        json!({"document": doc.clone(), "abandon": true}),
        limits,
    )
    .await
    .expect("the abandon finishes");
    assert_eq!(reply["abandoned"], true, "{reply}");
    holds_as_before(&ctx, &before, &doc, replay).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_abandon_finishes_after_a_key_of_a_node_was_removed_by_hand() {
    abandons_after_hand_changed_keys(HandKeys::Removed).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_abandon_finishes_after_a_key_was_merged_into_a_node_by_hand() {
    abandons_after_hand_changed_keys(HandKeys::Added).await;
}

/// An abandon run that read the marker before another abandon removed a unit is refused as a
/// lost write and deletes nothing. Both runs read the marker as abandoning, so only its count of
/// written units tells the stale run from the store.
#[tokio::test(flavor = "multi_thread")]
async fn an_abandon_that_loses_a_unit_to_another_run_deletes_nothing() {
    let doc = every_kind_export().await;
    let harness = Harness::new();
    let token = harness.token();
    let ctx = harness.ctx(&token);
    let limits = cut_into(&staged(&ctx, &doc).await.rows, 4);
    let digest = replay_units::digest(object(&doc)).expect("digest");
    replay_within(
        &ctx,
        json!({"document": doc.clone()}),
        stopping_after(limits, 3),
    )
    .await
    .expect("units one to three are written");
    let request = json!({"document": doc.clone(), "abandon": true});
    replay_within(&ctx, request.clone(), stopping_after(limits, 1))
        .await
        .expect("one abandon run removes unit three");
    let stale = marker_of(&ctx).await.expect("a marker");
    assert_eq!(stale.written(), 2);
    let graph = Graph::load_written(ctx.runtime, ctx.token)
        .await
        .expect("graph");
    let rows = stage_replay(
        ctx.token,
        object(&doc),
        &graph,
        &ReplayIds::Derived(stale.replay_id()),
    )
    .expect("the document stages");

    replay_within(&ctx, request, stopping_after(limits, 1))
        .await
        .expect("another abandon run removes unit two");
    let before = node_count(&ctx).await;
    let lost = replay_units::abandon(&ctx, rows, &digest, &stale, limits)
        .await
        .expect_err("the marker counts one unit");
    assert_eq!(reason(&lost), CONTENDED, "{lost}");
    assert_eq!(node_count(&ctx).await, before, "nothing was deleted");
    assert_eq!(marker_of(&ctx).await.expect("a marker").written(), 1);
}

/// `abandon: true` with no replay in progress, or with a replay of another document, is
/// refused and writes nothing, never taken for a plain replay; `abandon` is a boolean, and
/// `abandon: false` is a plain replay.
#[tokio::test(flavor = "multi_thread")]
async fn abandon_refuses_without_a_replay_of_its_document() {
    let doc = every_kind_export().await;
    let harness = Harness::new();
    let token = harness.token();
    let ctx = harness.ctx(&token);
    let refused = harness
        .registry
        .dispatch(
            "forms.replay",
            json!({"document": doc.clone(), "abandon": true}),
        )
        .await
        .expect_err("no replay to abandon");
    assert_eq!(reason(&refused), NOT_IN_PROGRESS, "{refused}");
    assert_eq!(node_count(&ctx).await, 0);
    assert!(marker_of(&ctx).await.is_none());
    let refused = harness
        .registry
        .dispatch(
            "forms.replay",
            json!({"document": doc.clone(), "abandon": "yes"}),
        )
        .await
        .expect_err("abandon is a boolean");
    assert!(
        refused.to_string().contains("abandon is true or false"),
        "{refused}"
    );

    let limits = cut_into(&staged(&ctx, &doc).await.rows, 3);
    replay_within(
        &ctx,
        json!({"document": doc.clone()}),
        stopping_after(limits, 1),
    )
    .await
    .expect("unit one is written");
    let written = node_count(&ctx).await;
    let mut changed = doc.clone();
    changed["nodes"][0]["name"] = json!("another name");
    let refused = replay_within(&ctx, json!({"document": changed, "abandon": true}), limits)
        .await
        .expect_err("the replay in progress is of another document");
    assert_eq!(reason(&refused), IN_PROGRESS, "{refused}");
    assert_eq!(node_count(&ctx).await, written);
    assert_eq!(marker_of(&ctx).await.expect("a marker").written(), 1);

    let other = Harness::new();
    let token = other.token();
    let ctx = other.ctx(&token);
    let reply = other
        .registry
        .dispatch(
            "forms.replay",
            json!({"document": doc.clone(), "abandon": false}),
        )
        .await
        .expect("abandon: false is a plain replay");
    assert_eq!(reply["replayed"], true, "{reply}");
    holds_exactly(&ctx, &doc).await;
}
