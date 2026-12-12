//! Forms writes that read the namespace before a concurrent write committed.

use khive_pack_kg as _;
use khive_runtime::{
    NamespaceToken, PackRegistry, RuntimeConfig, VerbRegistry, VerbRegistryBuilder,
};
use khive_types::{Namespace, Pack};

use super::*;
use crate::store::lost_on;
use crate::FormsPack;

struct Harness {
    runtime: khive_runtime::KhiveRuntime,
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
        let runtime = khive_runtime::KhiveRuntime::new(config).expect("in-memory runtime");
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

async fn seeded(ctx: &Ctx<'_>) {
    load(ctx, json!({"document": document()}))
        .await
        .expect("the form loads");
}

/// An item on RACE-1 printed as `label`, added without a field because the
/// proposed wording already names a field.
async fn unbound_item(ctx: &Ctx<'_>, label: &str, order: u32, proposed: &str) -> String {
    let added = add_item(
        ctx,
        json!({
            "form": "RACE-1",
            "item": {"label": label, "page": 1, "order": order, "item_kind": "text", "filled_by": "customer"},
            "field": {"name": proposed, "definition": "Name of the account holder.", "value_type": "text"}
        }),
    )
    .await
    .expect("the item is added");
    assert_eq!(added["status"], "match", "{added}");
    added["item"]["id"].as_str().expect("item id").to_owned()
}

fn new_field(name: &str) -> Value {
    json!({"name": name, "definition": format!("The {name} on the form."), "value_type": "text"})
}

async fn holder_of(ctx: &Ctx<'_>, wording: &str) -> Option<String> {
    ctx.runtime
        .get_entity_by_key(ctx.token, "concept", &wording_key(wording))
        .await
        .expect("key read")
        .map(|holder| holder.id.to_string())
}

async fn fields_answering(ctx: &Ctx<'_>, wording: &str) -> usize {
    let latest = Graph::load(ctx.runtime, ctx.token).await.expect("graph");
    latest.owners(wording, None).len()
}

fn document() -> Value {
    json!({
        "form_id": "RACE-1",
        "revision": "1",
        "title": "Two loads at once",
        "source": {"url": "https://forms.example/race-1.pdf", "sha256": "2".repeat(64)},
        "fields": [
            {"name": "holder name", "definition": "Name of the account holder.", "value_type": "text"}
        ],
        "items": [
            {"label": "Holder name", "page": 1, "order": 1, "item_kind": "text", "filled_by": "customer", "field": "holder name"}
        ]
    })
}

/// The second load reads the namespace before the first commits, so its
/// snapshot holds no form and its write reaches the revision claim, which the
/// first load already holds. The field is in the namespace before either
/// load reads it, so both reuse it and claim no wording.
#[tokio::test(flavor = "multi_thread")]
async fn a_load_that_loses_the_revision_claim_answers_already_loaded() {
    let harness = Harness::new();
    let token = harness.token();
    let ctx = harness.ctx(&token);
    let mut earlier = document();
    earlier["form_id"] = json!("RACE-0");
    earlier["source"] =
        json!({"url": "https://forms.example/race-0.pdf", "sha256": "1".repeat(64)});
    load(&ctx, json!({"document": earlier}))
        .await
        .expect("the earlier form loads");
    let stale = Graph::load(ctx.runtime, ctx.token).await.expect("graph");
    assert!(stale.form_by_key("form:RACE-1@1").is_none());

    let first = load(&ctx, json!({"document": document()}))
        .await
        .expect("the first load writes");
    assert_eq!(first["loaded"], true, "{first}");

    let second = load_from(&ctx, json!({"document": document()}), stale)
        .await
        .expect("the load that lost the claim answers");
    assert_eq!(second["loaded"], false, "{second}");
    assert_eq!(second["form"]["id"], first["form"]["id"], "{second}");
    assert_eq!(
        second["warnings"],
        json!(["form:RACE-1@1 is already loaded; nothing changed"]),
        "{second}"
    );

    let latest = Graph::load(ctx.runtime, ctx.token).await.expect("graph");
    assert_eq!(latest.of_type(FORM).len(), 2);
    assert_eq!(latest.of_type(FORM_ITEM).len(), 2);
    assert_eq!(latest.of_type(FIELD).len(), 1);
}

/// The `reason` a forms refusal names, when it names one.
fn refusal_reason(error: &RuntimeError) -> Option<String> {
    let RuntimeError::Khive(error) = error else {
        return None;
    };
    error.details()?.get("reason").map(str::to_owned)
}

/// `document()` under the same form id and revision, from another source.
fn changed_document() -> Value {
    let mut changed = document();
    changed["source"] =
        json!({"url": "https://forms.example/race-1.pdf", "sha256": "3".repeat(64)});
    changed
}

/// The one loaded RACE-1 form, its digest, and how many forms are loaded.
async fn loaded_race_form(ctx: &Ctx<'_>) -> (String, Option<String>, usize) {
    let latest = Graph::load(ctx.runtime, ctx.token).await.expect("graph");
    let form = latest
        .form_by_key("form:RACE-1@1")
        .expect("RACE-1@1 is loaded");
    (
        form.id.to_string(),
        prop_text(form, "source_sha256"),
        latest.of_type(FORM).len(),
    )
}

/// A load of a revision already in the namespace, read before the write: the
/// same document answers already loaded, and another document under that
/// revision is refused and changes nothing.
#[tokio::test(flavor = "multi_thread")]
async fn a_loaded_revision_refuses_another_document_and_answers_the_same_one() {
    let harness = Harness::new();
    let token = harness.token();
    let ctx = harness.ctx(&token);
    seeded(&ctx).await;

    // Control: a document whose digest has hex letters, given again with those letters in
    // capitals, keeps today's answer.
    let mut lower = document();
    lower["form_id"] = json!("RACE-2");
    lower["source"] = json!({"url": "https://forms.example/race-2.pdf", "sha256": "ab".repeat(32)});
    let first = load(&ctx, json!({"document": lower.clone()}))
        .await
        .expect("the form loads");
    assert!(first["form"]["id"].is_string(), "{first}");
    let mut same = lower;
    same["source"]["sha256"] = json!("AB".repeat(32));
    let again = load(&ctx, json!({"document": same}))
        .await
        .expect("the same document answers");
    assert_eq!(again["loaded"], false, "{again}");
    assert_eq!(again["form"]["id"], first["form"]["id"], "{again}");
    assert_eq!(
        again["warnings"],
        json!(["form:RACE-2@1 is already loaded; nothing changed"]),
        "{again}"
    );

    let (id, digest, forms) = loaded_race_form(&ctx).await;

    let error = load(&ctx, json!({"document": changed_document()}))
        .await
        .expect_err("another document under a loaded revision is refused");
    assert_eq!(
        refusal_reason(&error).as_deref(),
        Some("form_revision_source_mismatch"),
        "{error:?}"
    );
    let message = error.to_string();
    assert!(message.contains(&"2".repeat(64)), "{message}");
    assert!(message.contains(&"3".repeat(64)), "{message}");
    assert_eq!(loaded_race_form(&ctx).await, (id, digest, forms));
}

/// The same refusal where the load read the namespace before another load of
/// the revision committed, so it reaches the revision claim and loses it. Its
/// control, the same document on that path, is
/// `a_load_that_loses_the_revision_claim_answers_already_loaded`.
#[tokio::test(flavor = "multi_thread")]
async fn a_load_that_loses_the_revision_claim_to_another_document_is_refused() {
    let harness = Harness::new();
    let token = harness.token();
    let ctx = harness.ctx(&token);
    // As in the control, the field is in the namespace before the stale read,
    // so the load reaches the revision claim and no wording claim.
    let mut earlier = document();
    earlier["form_id"] = json!("RACE-0");
    earlier["source"] =
        json!({"url": "https://forms.example/race-0.pdf", "sha256": "1".repeat(64)});
    load(&ctx, json!({"document": earlier}))
        .await
        .expect("the earlier form loads");
    let stale = Graph::load(ctx.runtime, ctx.token).await.expect("graph");
    assert!(stale.form_by_key("form:RACE-1@1").is_none());
    seeded(&ctx).await;
    let before = loaded_race_form(&ctx).await;

    let error = load_from(&ctx, json!({"document": changed_document()}), stale)
        .await
        .expect_err("the load that lost the claim to another document is refused");
    assert_eq!(
        refusal_reason(&error).as_deref(),
        Some("form_revision_source_mismatch"),
        "{error:?}"
    );
    assert_eq!(loaded_race_form(&ctx).await, before);
    let latest = Graph::load(ctx.runtime, ctx.token).await.expect("graph");
    assert_eq!(latest.of_type(FORM).len(), 2);
    assert_eq!(latest.of_type(FORM_ITEM).len(), 2);
    assert_eq!(latest.of_type(FIELD).len(), 1);
}

async fn revision_holder(ctx: &Ctx<'_>, key: &str) -> Option<String> {
    ctx.runtime
        .get_entity_by_key(
            ctx.token,
            "concept",
            &form_revision_entity_key(key).expect("revision key"),
        )
        .await
        .expect("key read")
        .map(|holder| holder.id.to_string())
}

/// A revision written before forms claimed revision keys holds no claim.
/// Loading it again answers already loaded and stakes the claim, so a load
/// that read the namespace before the revision existed loses to it.
#[tokio::test(flavor = "multi_thread")]
async fn loading_a_revision_that_holds_no_claim_stakes_it() {
    let harness = Harness::new();
    let token = harness.token();
    let ctx = harness.ctx(&token);
    let empty = Graph::load(ctx.runtime, ctx.token).await.expect("graph");

    let mut writes = Writes::new(ctx.token);
    let unclaimed = writes
        .create_entity(
            FORM,
            "Two loads at once",
            None,
            map([
                ("form_id", json!("RACE-1")),
                ("revision", json!("1")),
                ("title", json!("Two loads at once")),
                ("source_url", json!("https://forms.example/race-1.pdf")),
                ("source_sha256", json!("2".repeat(64))),
            ]),
        )
        .expect("form entity");
    writes
        .commit(ctx.runtime, ctx.registry, ctx.token)
        .await
        .expect("a revision without its claim");
    assert_eq!(revision_holder(&ctx, "form:RACE-1@1").await, None);

    let again = load(&ctx, json!({"document": document()}))
        .await
        .expect("the load answers");
    assert_eq!(again["loaded"], false, "{again}");
    assert_eq!(again["form"]["id"], json!(unclaimed.to_string()), "{again}");
    assert_eq!(
        revision_holder(&ctx, "form:RACE-1@1").await,
        Some(unclaimed.to_string())
    );

    let raced = load_from(&ctx, json!({"document": document()}), empty)
        .await
        .expect("a load that read before the revision existed answers");
    assert_eq!(raced["loaded"], false, "{raced}");
    assert_eq!(raced["form"]["id"], json!(unclaimed.to_string()), "{raced}");

    let twice = load(&ctx, json!({"document": document()}))
        .await
        .expect("a claimed revision loads as already loaded");
    assert_eq!(twice["loaded"], false, "{twice}");
    let latest = Graph::load(ctx.runtime, ctx.token).await.expect("graph");
    assert_eq!(latest.of_type(FORM).len(), 1);
    assert_eq!(
        revision_holder(&ctx, "form:RACE-1@1").await,
        Some(unclaimed.to_string())
    );
}

/// A revision with no claim loaded from another document is refused, and
/// the refusal stakes no claim.
#[tokio::test(flavor = "multi_thread")]
async fn another_document_under_an_unclaimed_revision_stakes_no_claim() {
    let harness = Harness::new();
    let token = harness.token();
    let ctx = harness.ctx(&token);
    let mut writes = Writes::new(ctx.token);
    writes
        .create_entity(
            FORM,
            "Two loads at once",
            None,
            map([
                ("form_id", json!("RACE-1")),
                ("revision", json!("1")),
                ("title", json!("Two loads at once")),
                ("source_url", json!("https://forms.example/race-1.pdf")),
                ("source_sha256", json!("2".repeat(64))),
            ]),
        )
        .expect("form entity");
    writes
        .commit(ctx.runtime, ctx.registry, ctx.token)
        .await
        .expect("a revision without its claim");

    let refused = load(&ctx, json!({"document": changed_document()}))
        .await
        .expect_err("another document under the revision");
    assert_eq!(
        refusal_reason(&refused).as_deref(),
        Some("form_revision_source_mismatch"),
        "{refused}"
    );
    assert_eq!(revision_holder(&ctx, "form:RACE-1@1").await, None);
}

const BENEFICIARY: &str = "beneficiary name";

/// Two `forms.same` calls give one wording to two new fields. The one that
/// read the namespace first loses the wording's claim and writes nothing;
/// run again, it sees the field the first made.
#[tokio::test(flavor = "multi_thread")]
async fn a_new_field_that_loses_its_wording_to_another_writes_nothing() {
    let harness = Harness::new();
    let token = harness.token();
    let ctx = harness.ctx(&token);
    seeded(&ctx).await;
    let first_item = unbound_item(&ctx, "Beneficiary name", 2, "holder name").await;
    let second_item = unbound_item(&ctx, "Payee name", 3, "holder name").await;
    let stale = Graph::load(ctx.runtime, ctx.token).await.expect("graph");

    let first = same(
        &ctx,
        json!({"item": first_item, "new_field": new_field(BENEFICIARY)}),
    )
    .await
    .expect("the first writer makes the field");
    let lost = same_from(
        &ctx,
        json!({"item": second_item, "new_field": new_field(BENEFICIARY)}),
        stale,
    )
    .await
    .expect_err("the second writer read before the first committed");
    assert_eq!(
        lost_on(&lost).as_deref(),
        Some(wording_key(BENEFICIARY).as_str()),
        "{lost}"
    );

    let again = same(
        &ctx,
        json!({"item": second_item, "new_field": new_field(BENEFICIARY)}),
    )
    .await
    .expect_err("run again, the call sees the first field");
    assert!(
        again
            .to_string()
            .contains("field_name_taken: \"beneficiary name\" already names"),
        "{again}"
    );
    assert_eq!(fields_answering(&ctx, BENEFICIARY).await, 1);
    assert_eq!(
        holder_of(&ctx, BENEFICIARY).await.as_deref(),
        first["field"]["id"].as_str()
    );
}

/// The same race run concurrently: whichever commits first keeps the
/// wording, and the other answers as a later call would.
#[tokio::test(flavor = "multi_thread")]
async fn two_concurrent_new_fields_on_one_wording_leave_one_field() {
    let harness = Harness::new();
    let token = harness.token();
    let ctx = harness.ctx(&token);
    seeded(&ctx).await;
    let first_item = unbound_item(&ctx, "Beneficiary name", 2, "holder name").await;
    let second_item = unbound_item(&ctx, "Payee name", 3, "holder name").await;

    let (first, second) = tokio::join!(
        same(
            &ctx,
            json!({"item": first_item, "new_field": new_field(BENEFICIARY)})
        ),
        same(
            &ctx,
            json!({"item": second_item, "new_field": new_field(BENEFICIARY)})
        ),
    );
    let (made, refused) = match (first, second) {
        (Ok(made), Err(refused)) | (Err(refused), Ok(made)) => (made, refused),
        other => panic!("exactly one writer makes the field: {other:?}"),
    };
    assert!(
        refused
            .to_string()
            .contains("field_name_taken: \"beneficiary name\""),
        "{refused}"
    );
    assert_eq!(fields_answering(&ctx, BENEFICIARY).await, 1);
    assert_eq!(
        holder_of(&ctx, BENEFICIARY).await.as_deref(),
        made["field"]["id"].as_str()
    );
}

/// A key claim another entity holds rolls the whole write back and names the
/// key, which is what a writer that passed its read and then lost sees.
#[tokio::test(flavor = "multi_thread")]
async fn a_claim_another_field_holds_names_the_wording_it_lost_on() {
    let harness = Harness::new();
    let token = harness.token();
    let ctx = harness.ctx(&token);
    seeded(&ctx).await;
    let item = unbound_item(&ctx, "Account holder", 2, "holder name").await;
    let item = Uuid::parse_str(&item).expect("item id");

    let mut writes = Writes::new(ctx.token);
    writes.add_key(item, wording_key("holder name"));
    let Err(lost) = writes.commit(ctx.runtime, ctx.registry, ctx.token).await else {
        panic!("the loaded field holds the wording");
    };
    assert_eq!(
        lost_on(&lost).as_deref(),
        Some(wording_key("holder name").as_str()),
        "{lost}"
    );
}

/// Two `forms.same` calls bind one item. The item write carries what the
/// item held when read, so the call that read first loses on the item,
/// whether it names the same field or another.
#[tokio::test(flavor = "multi_thread")]
async fn an_item_bound_by_another_writer_is_not_bound_twice() {
    let harness = Harness::new();
    let token = harness.token();
    let ctx = harness.ctx(&token);
    seeded(&ctx).await;
    let payee = unbound_item(&ctx, "Payee name", 2, "holder name").await;
    same(
        &ctx,
        json!({"item": payee, "new_field": new_field(BENEFICIARY)}),
    )
    .await
    .expect("a second field");
    // The label is a wording of "holder name", so binding the item to
    // either field changes neither field and only the item write can lose.
    let item = unbound_item(&ctx, "Holder name", 3, "holder name").await;
    let stale_same_field = Graph::load(ctx.runtime, ctx.token).await.expect("graph");
    let stale_other_field = Graph::load(ctx.runtime, ctx.token).await.expect("graph");

    same(&ctx, json!({"item": item, "field": "holder name"}))
        .await
        .expect("the first writer binds the item");
    for (field, stale) in [
        (BENEFICIARY, stale_other_field),
        ("holder name", stale_same_field),
    ] {
        let lost = same_from(&ctx, json!({"item": item, "field": field}), stale)
            .await
            .expect_err("the second writer read the item unbound");
        assert_eq!(
            lost_on(&lost).as_deref(),
            Some(format!("entity {item}").as_str()),
            "{field}: {lost}"
        );
    }

    let again = same(&ctx, json!({"item": item, "field": BENEFICIARY}))
        .await
        .expect_err("run again, the call sees the item bound");
    assert!(again.to_string().contains("item_already_bound"), "{again}");
    let latest = Graph::load(ctx.runtime, ctx.token).await.expect("graph");
    let item = Uuid::parse_str(&item).expect("item id");
    assert_eq!(latest.out(item, EdgeRelation::VariantOf).len(), 1);
}

/// `forms.split` gives the narrow field a wording another writer gave a new
/// field after the split read the namespace.
#[tokio::test(flavor = "multi_thread")]
async fn a_split_that_loses_its_new_name_writes_nothing() {
    let harness = Harness::new();
    let token = harness.token();
    let ctx = harness.ctx(&token);
    seeded(&ctx).await;
    let split_item = unbound_item(&ctx, "Beneficiary name", 2, "holder name").await;
    let other_item = unbound_item(&ctx, "Payee name", 3, "holder name").await;
    let stale = Graph::load(ctx.runtime, ctx.token).await.expect("graph");
    let split_params = json!({
        "field": "holder name", "item": split_item, "existing_name": "account holder name",
        "new_name": BENEFICIARY, "new_definition": "Name of the person the account pays."
    });

    same(
        &ctx,
        json!({"item": other_item, "new_field": new_field(BENEFICIARY)}),
    )
    .await
    .expect("the first writer makes the field");
    let lost = split_from(&ctx, split_params.clone(), stale)
        .await
        .expect_err("the split read before the field existed");
    assert_eq!(
        lost_on(&lost).as_deref(),
        Some(wording_key(BENEFICIARY).as_str()),
        "{lost}"
    );

    let again = split(&ctx, split_params)
        .await
        .expect_err("run again, the split sees the field");
    assert!(
        again
            .to_string()
            .contains("field_name_taken: \"beneficiary name\" already names"),
        "{again}"
    );
    assert_eq!(fields_answering(&ctx, BENEFICIARY).await, 1);
    assert_eq!(fields_answering(&ctx, "account holder name").await, 0);
}

/// A split name with no word in it folds to nothing and claims no wording.
#[tokio::test(flavor = "multi_thread")]
async fn a_split_name_that_folds_to_nothing_claims_nothing() {
    let harness = Harness::new();
    let token = harness.token();
    let ctx = harness.ctx(&token);
    seeded(&ctx).await;
    let item = unbound_item(&ctx, "Beneficiary name", 2, "holder name").await;
    let made = split(
        &ctx,
        json!({
            "field": "holder name", "item": item, "existing_name": "account holder name",
            "new_name": "--", "new_definition": "Name of the person the account pays."
        }),
    )
    .await
    .expect("the split writes");
    assert_eq!(made["status"], "split", "{made}");
    assert_eq!(holder_of(&ctx, "--").await, None);
    assert_eq!(
        holder_of(&ctx, "account holder name").await.as_deref(),
        made["existing"]["id"].as_str()
    );
}

/// `forms.load` makes a field whose name another writer gave a new field
/// after the load read the namespace; run again, the load reuses it.
#[tokio::test(flavor = "multi_thread")]
async fn a_load_that_loses_a_field_name_reuses_the_field_when_run_again() {
    let harness = Harness::new();
    let token = harness.token();
    let ctx = harness.ctx(&token);
    seeded(&ctx).await;
    let item = unbound_item(&ctx, "Payee name", 2, "holder name").await;
    let stale = Graph::load(ctx.runtime, ctx.token).await.expect("graph");
    let second_form = json!({
        "form_id": "RACE-2",
        "revision": "1",
        "title": "A second form",
        "source": {"url": "https://forms.example/race-2.pdf", "sha256": "3".repeat(64)},
        "fields": [new_field(BENEFICIARY)],
        "items": [
            {"label": "Beneficiary", "page": 1, "order": 1, "item_kind": "text", "filled_by": "customer", "field": BENEFICIARY}
        ]
    });

    same(
        &ctx,
        json!({"item": item, "new_field": new_field(BENEFICIARY)}),
    )
    .await
    .expect("the first writer makes the field");
    let lost = load_from(&ctx, json!({"document": second_form}), stale)
        .await
        .expect_err("the load read before the field existed");
    assert_eq!(
        lost_on(&lost).as_deref(),
        Some(wording_key(BENEFICIARY).as_str()),
        "{lost}"
    );

    let loaded = load(&ctx, json!({"document": second_form}))
        .await
        .expect("run again, the load reuses the field");
    assert_eq!(loaded["counts"]["fields_reused"], 1, "{loaded}");
    assert_eq!(fields_answering(&ctx, BENEFICIARY).await, 1);
}

/// A field keeps the claim on a wording it no longer answers to, so the
/// wording is not given to another field. No forms verb takes a wording off
/// a field (a split hands the shared wording to the general field, which
/// answers to it); the field here is edited outside the verbs.
#[tokio::test(flavor = "multi_thread")]
async fn a_former_name_is_not_given_to_another_field() {
    let harness = Harness::new();
    let token = harness.token();
    let ctx = harness.ctx(&token);
    seeded(&ctx).await;
    let first = unbound_item(&ctx, "Alpha line", 2, "holder name").await;
    let made = same(
        &ctx,
        json!({"item": first, "new_field": {"name": "alpha", "definition": "The alpha value.", "value_type": "text", "aliases": ["a wording"]}}),
    )
    .await
    .expect("alpha is made");
    let alpha = made["field"]["id"].as_str().expect("alpha id").to_owned();
    let graph = Graph::load(ctx.runtime, ctx.token).await.expect("graph");
    let field = graph
        .get(Uuid::parse_str(&alpha).expect("alpha id"))
        .expect("alpha");
    let mut properties = props(field);
    properties.insert("aliases".to_owned(), json!(["alpha"]));
    let mut writes = Writes::new(ctx.token);
    writes
        .update_entity(field, None, None, Some(properties))
        .expect("update");
    let Ok(_) = writes.commit(ctx.runtime, ctx.registry, ctx.token).await else {
        panic!("alpha no longer answers to \"a wording\"");
    };
    assert_eq!(fields_answering(&ctx, "a wording").await, 0);
    assert_eq!(holder_of(&ctx, "a wording").await, Some(alpha));

    let second = unbound_item(&ctx, "Second line", 3, "holder name").await;
    let refused = same(
        &ctx,
        json!({"item": second, "new_field": new_field("a wording")}),
    )
    .await
    .expect_err("a former name of alpha");
    assert!(
        refused.to_string().contains(
            "field_name_taken: \"a wording\" was a name of field \"alpha\", which keeps it"
        ),
        "{refused}"
    );

    let made = same(
        &ctx,
        json!({"item": second, "new_field": {"name": "delta", "definition": "The delta value.", "value_type": "text", "aliases": ["a wording"]}}),
    )
    .await
    .expect("delta is made without the former name");
    assert_eq!(
        made["warnings"],
        json!([
            "\"a wording\" was a name of field \"alpha\", so it was not added as an alias of \"delta\""
        ]),
        "{made}"
    );
    assert_eq!(fields_answering(&ctx, "a wording").await, 0);
}

/// A field made before wordings were claimed holds no key; the check on the
/// namespace as read still refuses its name.
#[tokio::test(flavor = "multi_thread")]
async fn a_field_with_no_claim_still_keeps_its_name() {
    let harness = Harness::new();
    let token = harness.token();
    let ctx = harness.ctx(&token);
    seeded(&ctx).await;
    let mut writes = Writes::new(ctx.token);
    writes
        .create_entity(
            FIELD,
            "legacy name",
            None,
            map([
                (
                    "definition",
                    json!("A field made before wordings were claimed."),
                ),
                ("value_type", json!("text")),
            ]),
        )
        .expect("field");
    writes
        .commit(ctx.runtime, ctx.registry, ctx.token)
        .await
        .expect("the field is written with no claim");
    assert_eq!(holder_of(&ctx, "legacy name").await, None);

    let item = unbound_item(&ctx, "Legacy line", 2, "holder name").await;
    let refused = same(
        &ctx,
        json!({"item": item, "new_field": new_field("legacy name")}),
    )
    .await
    .expect_err("the field answers to its name");
    assert!(
        refused
            .to_string()
            .contains("field_name_taken: \"legacy name\" already names"),
        "{refused}"
    );
    assert_eq!(fields_answering(&ctx, "legacy name").await, 1);
}

/// Long, non-Latin, slashed and punctuated wordings are claimed as written.
#[tokio::test(flavor = "multi_thread")]
async fn every_kind_of_wording_is_claimed_by_its_field() {
    let harness = Harness::new();
    let token = harness.token();
    let ctx = harness.ctx(&token);
    seeded(&ctx).await;
    let long = format!("{}long end", "wording ".repeat(24));
    assert_eq!(long.chars().count(), 200);
    let wordings = [
        long.as_str(),
        "\u{59d3}\u{540d}",
        "date/place of birth",
        "BRANCH-48@exclusive",
    ];
    for (order, wording) in (2..).zip(wordings) {
        let item = unbound_item(&ctx, &format!("Line {order}"), order, "holder name").await;
        let made = same(&ctx, json!({"item": item, "new_field": new_field(wording)}))
            .await
            .unwrap_or_else(|error| panic!("{wording}: {error}"));
        assert_eq!(
            holder_of(&ctx, wording).await.as_deref(),
            made["field"]["id"].as_str(),
            "{wording}"
        );
    }
}

/// `document()` under another form id and source, with `extra` set on it.
fn other_form(form_id: &str, extra: &Value) -> Value {
    let mut doc = document();
    doc["form_id"] = json!(form_id);
    doc["source"] =
        json!({"url": format!("https://forms.example/{form_id}.pdf"), "sha256": "4".repeat(64)});
    for (key, value) in extra.as_object().expect("an object") {
        doc[key.as_str()] = value.clone();
    }
    doc
}

/// forms.load of `document` whose first attempt reads `stale`, as a load that
/// read the namespace before a concurrent load committed does.
async fn load_after(ctx: &Ctx<'_>, document: &Value, stale: Graph) -> Result<Value, RuntimeError> {
    let mut stale = Some(stale);
    attempts(ctx, |graph| {
        let read = stale.take().unwrap_or(graph);
        load_from(ctx, json!({"document": document.clone()}), read)
    })
    .await
}

async fn holder_of_key(ctx: &Ctx<'_>, key: &str) -> Option<Uuid> {
    ctx.runtime
        .get_entity_by_key(ctx.token, "concept", key)
        .await
        .expect("key read")
        .map(|holder| holder.id)
}

/// Two loads of different forms that declare one new document type: the
/// load that read the namespace before the other committed loses the type's
/// claim, writes nothing, reads again and links its form to the other's type.
#[tokio::test(flavor = "multi_thread")]
async fn a_load_that_loses_a_document_type_claim_links_its_form_to_the_winner() {
    let harness = Harness::new();
    let token = harness.token();
    let ctx = harness.ctx(&token);
    seeded(&ctx).await;
    let permit = json!({"document_type": {"id": "permit-application", "name": "Permit application", "origin": "applicant"}});
    let stale = Graph::load(ctx.runtime, ctx.token).await.expect("graph");
    let stale_again = Graph::load(ctx.runtime, ctx.token).await.expect("graph");
    assert!(stale.document_type_by_id("permit-application").is_none());

    let first = load(&ctx, json!({"document": other_form("RACE-A", &permit)}))
        .await
        .expect("the first load writes");
    let type_id = first["document_type"]["id"]
        .as_str()
        .expect("type id")
        .to_owned();
    assert_eq!(
        holder_of_key(&ctx, &document_type_entity_key("permit-application"))
            .await
            .map(|id| id.to_string()),
        Some(type_id.clone())
    );

    let lost = load_from(
        &ctx,
        json!({"document": other_form("RACE-B", &permit)}),
        stale,
    )
    .await
    .expect_err("a write from the earlier read loses the type's claim");
    assert_eq!(
        lost_on(&lost),
        Some(document_type_entity_key("permit-application")),
        "{lost}"
    );
    let latest = Graph::load(ctx.runtime, ctx.token).await.expect("graph");
    assert!(latest.form_by_key("form:RACE-B@1").is_none());

    let second = load_after(&ctx, &other_form("RACE-B", &permit), stale_again)
        .await
        .expect("the load reads again and writes");
    assert_eq!(second["loaded"], true, "{second}");
    assert_eq!(second["document_type"]["id"], json!(type_id), "{second}");
    let latest = Graph::load(ctx.runtime, ctx.token).await.expect("graph");
    let permits: Vec<_> = latest
        .of_type(DOCUMENT_TYPE)
        .into_iter()
        .filter(|t| prop_text(t, "document_type_id").as_deref() == Some("permit-application"))
        .collect();
    assert_eq!(permits.len(), 1);
    assert_eq!(latest.out(permits[0].id, EdgeRelation::Contains).len(), 2);
}

/// The same for an issuer, named by two documents in different case.
#[tokio::test(flavor = "multi_thread")]
async fn a_load_that_loses_an_issuer_claim_links_its_form_to_the_winner() {
    let harness = Harness::new();
    let token = harness.token();
    let ctx = harness.ctx(&token);
    seeded(&ctx).await;
    let stale = Graph::load(ctx.runtime, ctx.token).await.expect("graph");
    let stale_again = Graph::load(ctx.runtime, ctx.token).await.expect("graph");

    let first = load(
        &ctx,
        json!({"document": other_form("RACE-A", &json!({"issuer": {"name": "City of Example", "jurisdiction": "US"}}))}),
    )
    .await
    .expect("the first load writes");
    assert_eq!(first["counts"]["issuers"], 1, "{first}");
    let shouted = other_form(
        "RACE-B",
        &json!({"issuer": {"name": "CITY OF EXAMPLE", "jurisdiction": "US"}}),
    );

    let lost = load_from(&ctx, json!({"document": shouted.clone()}), stale)
        .await
        .expect_err("a write from the earlier read loses the issuer's claim");
    assert_eq!(
        lost_on(&lost),
        Some(issuer_entity_key("City of Example")),
        "{lost}"
    );

    let second = load_after(&ctx, &shouted, stale_again)
        .await
        .expect("the load reads again and writes");
    assert_eq!(second["loaded"], true, "{second}");
    assert_eq!(second["counts"]["issuers"], 0, "{second}");
    let latest = Graph::load(ctx.runtime, ctx.token).await.expect("graph");
    let issuers = latest.of_type(FORM_ISSUER);
    assert_eq!(issuers.len(), 1);
    assert_eq!(
        holder_of_key(&ctx, &issuer_entity_key("city of example")).await,
        Some(issuers[0].id)
    );
    assert_eq!(latest.out(issuers[0].id, EdgeRelation::Contains).len(), 2);
}

/// A replayed document type and issuer hold the claims a load gives them, so
/// a load racing the replay cannot make either a second time.
#[tokio::test(flavor = "multi_thread")]
async fn a_replayed_document_type_and_issuer_hold_their_claims() {
    let source = Harness::new();
    let source_token = source.token();
    let source_ctx = source.ctx(&source_token);
    load(
        &source_ctx,
        json!({"document": other_form("RACE-A", &json!({"issuer": {"name": "City of Example", "jurisdiction": "US"}}))}),
    )
    .await
    .expect("the form loads");
    let exported = crate::handlers::read::export(&source_ctx, json!({}))
        .await
        .expect("export");

    let target = Harness::new();
    let target_token = target.token();
    let target_ctx = target.ctx(&target_token);
    replay(&target_ctx, json!({"document": exported}))
        .await
        .expect("the replay writes");
    let latest = Graph::load(target_ctx.runtime, target_ctx.token)
        .await
        .expect("graph");
    let document_type = latest
        .document_type_by_id("RACE-A")
        .expect("the minted type");
    let issuer = latest.of_type(FORM_ISSUER)[0].id;
    assert_eq!(
        holder_of_key(&target_ctx, &document_type_entity_key("RACE-A")).await,
        Some(document_type.id)
    );
    assert_eq!(
        holder_of_key(&target_ctx, &issuer_entity_key("City of Example")).await,
        Some(issuer)
    );
}

/// A wording whose claim an entity other than a field holds is refused at
/// once: no later read changes the answer, so the write does not read again
/// until it is contended.
#[tokio::test(flavor = "multi_thread")]
async fn a_wording_held_by_no_field_is_refused_at_once() {
    let harness = Harness::new();
    let token = harness.token();
    let ctx = harness.ctx(&token);
    seeded(&ctx).await;
    let mut writes = Writes::new(ctx.token);
    let issuer = writes
        .create_entity(FORM_ISSUER, "orphan wording", None, Map::new())
        .expect("issuer");
    writes.add_key(issuer, wording_key("orphan wording"));
    writes
        .commit(ctx.runtime, ctx.registry, ctx.token)
        .await
        .expect("the issuer holds the wording's claim");
    assert_eq!(
        holder_of(&ctx, "orphan wording").await,
        Some(issuer.to_string())
    );

    let item = unbound_item(&ctx, "Orphan line", 2, "holder name").await;
    let refused = same(
        &ctx,
        json!({"item": item, "new_field": new_field("orphan wording")}),
    )
    .await
    .expect_err("the issuer holds the wording");
    assert_eq!(lost_on(&refused), None, "{refused}");
    assert!(
        refused
            .to_string()
            .contains("field_name_taken: \"orphan wording\" already names \"orphan wording\""),
        "{refused}"
    );

    let made = same(
        &ctx,
        json!({"item": item, "new_field": {"name": "beta", "definition": "The beta value.", "value_type": "text", "aliases": ["orphan wording"]}}),
    )
    .await
    .expect("beta is made without the alias");
    assert_eq!(
        made["warnings"],
        json!([
            "\"orphan wording\" already names \"orphan wording\", so it was not added as an alias of \"beta\""
        ]),
        "{made}"
    );
    assert_eq!(
        holder_of(&ctx, "orphan wording").await,
        Some(issuer.to_string())
    );
}

/// forms.same with a new field logs the decision on that field, as binding to
/// an existing field does.
#[tokio::test(flavor = "multi_thread")]
async fn a_new_field_from_same_logs_its_decision_on_the_field() {
    let harness = Harness::new();
    let token = harness.token();
    let ctx = harness.ctx(&token);
    seeded(&ctx).await;
    let item = unbound_item(&ctx, "Gamma line", 2, "holder name").await;
    let made = same(&ctx, json!({"item": item, "new_field": new_field("gamma")}))
        .await
        .expect("gamma is made");
    assert_eq!(made["field"]["name"], "gamma", "{made}");
    let exported = crate::handlers::read::export(&ctx, json!({}))
        .await
        .expect("export");
    let decisions: Vec<&Value> = exported["log"]
        .as_array()
        .expect("log")
        .iter()
        .filter(|entry| entry["properties"]["field"] == "gamma")
        .collect();
    assert_eq!(decisions.len(), 1, "{exported}");
    let decision = decisions[0];
    assert_eq!(decision["properties"]["verb"], "forms.same", "{decision}");
    assert_eq!(
        decision["properties"]["wording"], "Gamma line",
        "{decision}"
    );
    assert!(decision["properties"]["form"].is_string(), "{decision}");
    assert_eq!(
        decision["annotates"].as_array().map(Vec::len),
        Some(1),
        "{decision}"
    );
    assert!(
        decision["content"]
            .as_str()
            .unwrap_or_default()
            .contains("means the new field \"gamma\""),
        "{decision}"
    );
}

/// The export of `document` loaded into a namespace of its own.
async fn exported(document: Value) -> Value {
    let source = Harness::new();
    let token = source.token();
    let ctx = source.ctx(&token);
    load(&ctx, json!({"document": document}))
        .await
        .expect("the form loads");
    crate::handlers::read::export(&ctx, json!({}))
        .await
        .expect("export")
}

/// RACE-B, whose one field is named "account holder" and answers to
/// "holder name" as well.
fn account_holder_form() -> Value {
    let mut doc = other_form("RACE-B", &json!({}));
    doc["fields"] = json!([{
        "name": "account holder",
        "definition": "Name of the account holder.",
        "value_type": "text",
        "aliases": ["holder name"]
    }]);
    doc["items"][0]["field"] = json!("account holder");
    doc
}

/// A replayed field claims its name and each alias, so a later write does not
/// give either to another field.
#[tokio::test(flavor = "multi_thread")]
async fn a_replayed_field_holds_its_wording_claims() {
    let exported = exported(account_holder_form()).await;
    let target = Harness::new();
    let token = target.token();
    let ctx = target.ctx(&token);
    replay(&ctx, json!({"document": exported}))
        .await
        .expect("the replay writes");
    let latest = Graph::load(ctx.runtime, ctx.token).await.expect("graph");
    let fields = latest.of_type(FIELD);
    assert_eq!(fields.len(), 1);
    let field = fields[0].id.to_string();
    assert_eq!(
        holder_of(&ctx, "account holder").await.as_deref(),
        Some(field.as_str())
    );
    assert_eq!(
        holder_of(&ctx, "holder name").await.as_deref(),
        Some(field.as_str())
    );
}

/// forms.replay writes fields only into a namespace that holds none.
#[tokio::test(flavor = "multi_thread")]
async fn a_replay_into_a_namespace_that_holds_fields_writes_nothing() {
    let exported = exported(account_holder_form()).await;
    let target = Harness::new();
    let token = target.token();
    let ctx = target.ctx(&token);
    let mut doc = other_form("RACE-C", &json!({}));
    doc["fields"][0]["name"] = json!("other name");
    doc["items"][0]["field"] = json!("other name");
    load(&ctx, json!({"document": doc}))
        .await
        .expect("the other form loads");
    let before = Graph::load(ctx.runtime, ctx.token)
        .await
        .expect("graph")
        .nodes()
        .count();

    let refused = replay(&ctx, json!({"document": exported}))
        .await
        .expect_err("the namespace holds a field");
    assert!(
        refused
            .to_string()
            .contains("replay_namespace_holds_fields: the namespace holds 1 field(s)"),
        "{refused}"
    );
    let after = Graph::load(ctx.runtime, ctx.token).await.expect("graph");
    assert_eq!(after.nodes().count(), before);
    assert_eq!(holder_of(&ctx, "account holder").await, None);
}

/// Two replays at once into an empty namespace: the one that read it before
/// the other committed loses a wording claim, writes nothing, reads again and
/// is refused because the namespace now holds fields.
#[tokio::test(flavor = "multi_thread")]
async fn a_replay_that_loses_a_wording_claim_writes_nothing() {
    let first = exported(document()).await;
    let second = exported(account_holder_form()).await;
    let target = Harness::new();
    let token = target.token();
    let ctx = target.ctx(&token);
    let stale = Graph::load(ctx.runtime, ctx.token).await.expect("graph");
    replay(&ctx, json!({"document": first}))
        .await
        .expect("the first replay writes");
    let held = holder_of(&ctx, "holder name").await;
    assert!(held.is_some());

    let lost = replay_from(&ctx, json!({"document": second.clone()}), stale)
        .await
        .expect_err("the first replay holds \"holder name\"");
    assert_eq!(lost_on(&lost), Some(wording_key("holder name")), "{lost}");
    let refused = replay(&ctx, json!({"document": second}))
        .await
        .expect_err("the namespace now holds a field");
    assert!(
        refused
            .to_string()
            .contains("replay_namespace_holds_fields"),
        "{refused}"
    );
    let latest = Graph::load(ctx.runtime, ctx.token).await.expect("graph");
    assert_eq!(latest.of_type(FIELD).len(), 1);
    assert_eq!(holder_of(&ctx, "holder name").await, held);
    assert_eq!(holder_of(&ctx, "account holder").await, None);
}

/// A document in which two fields answer to one wording is refused whole.
#[tokio::test(flavor = "multi_thread")]
async fn a_replay_of_two_fields_on_one_wording_writes_nothing() {
    let source = Harness::new();
    let source_token = source.token();
    let source_ctx = source.ctx(&source_token);
    seeded(&source_ctx).await;
    let item = unbound_item(&source_ctx, "Alpha line", 2, "holder name").await;
    same(
        &source_ctx,
        json!({"item": item, "new_field": new_field("alpha")}),
    )
    .await
    .expect("alpha is made");
    let mut exported = crate::handlers::read::export(&source_ctx, json!({}))
        .await
        .expect("export");
    let mut changed = 0;
    for node in exported["nodes"].as_array_mut().expect("nodes") {
        if node["type"] == FIELD && node["name"] == "alpha" {
            node["properties"]["aliases"] = json!(["Holder  Name"]);
            changed += 1;
        }
    }
    assert_eq!(changed, 1, "{exported}");

    let target = Harness::new();
    let token = target.token();
    let ctx = target.ctx(&token);
    let refused = replay(&ctx, json!({"document": exported}))
        .await
        .expect_err("two fields answer to \"holder name\"");
    assert!(
        refused
            .to_string()
            .contains("replay_wording_shared: fields \""),
        "{refused}"
    );
    let latest = Graph::load(ctx.runtime, ctx.token).await.expect("graph");
    assert_eq!(latest.nodes().count(), 0);
}

fn namespace(name: &str) -> Namespace {
    Namespace::parse(name).expect("namespace")
}

/// A write decides what is already there from the namespace it writes. A request that writes
/// one namespace and reads another holding the same revision loads the form into its own
/// namespace, and adds an item to that copy, leaving the other namespace's form as it was.
#[tokio::test(flavor = "multi_thread")]
async fn a_revision_held_in_another_read_namespace_loads_into_the_write_namespace() {
    let harness = Harness::new();
    let held = harness
        .runtime
        .authorize(namespace("forms-held"))
        .expect("namespace");
    let held_ctx = harness.ctx(&held);
    seeded(&held_ctx).await;

    let office = harness
        .runtime
        .authorize_with_visibility(namespace("permit-office"), vec![namespace("forms-held")])
        .expect("namespace");
    let office_ctx = harness.ctx(&office);
    let loaded = load(&office_ctx, json!({"document": document()}))
        .await
        .expect("the revision loads into the write namespace");
    assert_eq!(loaded["loaded"], true, "{loaded}");
    add_item(
        &office_ctx,
        json!({
            "form": "RACE-1",
            "item": {"label": "Office reference", "page": 1, "order": 2, "item_kind": "text", "filled_by": "customer"},
            "field": new_field("office reference")
        }),
    )
    .await
    .expect("the item is added to the write namespace's form");

    let written = Graph::load_written(office_ctx.runtime, office_ctx.token)
        .await
        .expect("graph");
    assert_eq!(written.of_type(FORM).len(), 1);
    assert_eq!(written.of_type(FORM_ITEM).len(), 2);
    let original = Graph::load(held_ctx.runtime, held_ctx.token)
        .await
        .expect("graph");
    assert_eq!(original.of_type(FORM).len(), 1);
    assert_eq!(original.of_type(FORM_ITEM).len(), 1);
    assert_ne!(
        written.of_type(FORM)[0].id,
        original.of_type(FORM)[0].id,
        "the write namespace holds its own form"
    );

    // The same load from a namespace that reads only itself.
    let alone = harness
        .runtime
        .authorize(namespace("permit-desk"))
        .expect("namespace");
    let alone_loaded = load(&harness.ctx(&alone), json!({"document": document()}))
        .await
        .expect("the revision loads");
    assert_eq!(alone_loaded["loaded"], true, "{alone_loaded}");
}

/// The values of `delivery` as each attempt of a write reading `reads` saw them, and the
/// write's answer.
async fn delivery_values_seen(ctx: &Ctx<'_>, reads: &DocumentReads) -> (Vec<usize>, Value) {
    let seen = std::sync::Mutex::new(Vec::new());
    let answer = attempts_reading(ctx, Some(reads), |graph| {
        let seen = &seen;
        async move {
            let field = graph.find_field("delivery")?.id;
            let values = graph.values_of_field(field).len();
            seen.lock().expect("seen").push(values);
            graph.answered_from_reads()?;
            Ok(json!(values))
        }
    })
    .await
    .expect("the write answers");
    (seen.into_inner().expect("seen"), answer)
}

/// A write on the graph read for one document reaches a field the document does not name,
/// by a route the document's texts do not cover. Its edge query is not answered from the
/// empty edge list: the attempt is dropped and the write reads the whole namespace.
#[tokio::test(flavor = "multi_thread")]
async fn a_field_reached_outside_the_document_reads_the_whole_namespace() {
    let harness = Harness::new();
    let token = harness.token();
    let ctx = harness.ctx(&token);
    let mut seed = document();
    seed["fields"]
        .as_array_mut()
        .expect("fields")
        .push(json!({
            "name": "delivery", "definition": "How the recipient receives the document.",
            "value_type": "choice",
            "values": [{"name": "post", "definition": "By mail."}, {"name": "collect", "definition": "In person."}]
        }));
    load(&ctx, json!({"document": seed}))
        .await
        .expect("the form loads");

    let unnamed = DocumentReads::new(&json!({"form_id": "OTHER-1"}), Vec::new());
    let (seen, answer) = delivery_values_seen(&ctx, &unnamed).await;
    assert_eq!(seen, [0, 2], "the partial read's empty answer is dropped");
    assert_eq!(answer, json!(2));

    // Control: a document naming the field answers from its own read, once.
    let named = DocumentReads::new(&json!({"field": "Delivery"}), Vec::new());
    let (seen, answer) = delivery_values_seen(&ctx, &named).await;
    assert_eq!(seen, [2]);
    assert_eq!(answer, json!(2));
}

/// A form document carrying each of the top-level members a form document takes.
fn every_member() -> Value {
    json!({
        "form_id": "MEMBERS-1",
        "revision": "1",
        "title": "Every member",
        "printed_number": "M-1",
        "printed_edition": "Rev. 1",
        "source": {"url": "https://forms.example/members-1.pdf", "sha256": "7".repeat(64)},
        "document_type": {"id": "members-permit", "name": "Members permit", "origin": "applicant"},
        "issuer": {"name": "Office of Example", "jurisdiction": "US"},
        "terms": {"kinds": ["party"], "roles": ["applicant"],
            "purposes": [{"name": "filing", "definition": "Filing with the office."}]},
        "purposes": ["filing"],
        "subjects": [{"id": "applicant", "kind": "party", "role": "applicant"}],
        "fields": [
            {"name": "gate", "definition": "Whether the condition applies.", "value_type": "choice",
             "values": [{"name": "yes", "definition": "It applies."}, {"name": "no", "definition": "It does not apply."}]},
            {"name": "detail", "definition": "The supporting detail.", "value_type": "text"},
            {"name": "note", "definition": "A note to the office.", "value_type": "text"}
        ],
        "sections": [{"label": "Part A", "order": 1}],
        "items": [
            {"label": "Gate", "page": 1, "order": 1, "item_kind": "choice", "filled_by": "applicant", "about": "applicant", "section": "Part A", "field": "gate"},
            {"label": "Detail", "page": 1, "order": 2, "item_kind": "text", "filled_by": "applicant", "about": "applicant", "necessity": "optional", "section": "Part A", "field": "detail"},
            {"label": "Note", "page": 1, "order": 3, "item_kind": "text", "filled_by": "applicant", "about": "applicant", "necessity": "optional", "section": "Part A", "field": "note"}
        ],
        "rules": [
            {"text": "Give the detail if the condition applies.", "page": 1, "depends_on": [{"field": "gate", "value": "yes"}], "enables": [{"item": "Detail"}]}
        ],
        "relations": [{"relation": "competes_with", "form": "MEMBERS-2"}],
        "constraints": [
            {"must": "differ", "text": "The note and the detail differ.",
             "lines": [{"subject": "applicant", "field": "detail"}, {"subject": "applicant", "field": "note"}]}
        ]
    })
}

/// forms.load refuses a member outside `DOCUMENT_MEMBERS` before it reads the document, so the
/// list and what the load reads must hold the same members. Each listed member is read: a
/// document carrying all of them loads, and the same document with one member given a value of
/// the wrong shape is refused naming that member. Each member the load reads by name is listed:
/// the readers in write.rs and lines.rs take a member as `(doc, "name")`, and the two printed
/// identifiers are read by `params::validate_printed_identifiers`.
#[tokio::test(flavor = "multi_thread")]
async fn the_document_members_are_the_members_the_load_reads() {
    let listed: std::collections::BTreeSet<&str> = DOCUMENT_MEMBERS.iter().copied().collect();
    assert_eq!(
        listed.len(),
        DOCUMENT_MEMBERS.len(),
        "no member is listed twice"
    );
    let document = every_member();
    let carried: std::collections::BTreeSet<&str> = document
        .as_object()
        .expect("document")
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(carried, listed, "the document carries every listed member");

    let harness = Harness::new();
    let token = harness.token();
    load(&harness.ctx(&token), json!({"document": document.clone()}))
        .await
        .expect("a document carrying every member loads");
    for member in DOCUMENT_MEMBERS {
        let mut refusals = Vec::new();
        for wrong in [json!([]), json!({})] {
            let mut changed = document.clone();
            changed[*member] = wrong;
            let harness = Harness::new();
            let token = harness.token();
            if let Err(error) = load(&harness.ctx(&token), json!({"document": changed})).await {
                refusals.push(error.to_string());
            }
        }
        assert!(
            refusals.iter().any(|refusal| refusal.contains(member)),
            "{member} given a value of the wrong shape is not refused by name, so the load does not read it: {refusals:?}"
        );
    }

    let mut read = std::collections::BTreeSet::new();
    for source in [include_str!("write.rs"), include_str!("lines.rs")] {
        for (at, opening) in source.match_indices("(doc, \"") {
            let rest = &source[at + opening.len()..];
            read.insert(&rest[..rest.find('"').expect("a closing quote")]);
        }
    }
    read.extend(["printed_number", "printed_edition"]);
    assert_eq!(
        read, listed,
        "the members the load reads by name are the listed members"
    );
}

#[path = "write_replay_units_tests.rs"]
mod replay_units_tests;
