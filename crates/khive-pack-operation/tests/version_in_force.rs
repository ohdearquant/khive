//! The version in force (ADR-222 A44.6) against an in-memory store: `effective_from` on `define`,
//! the version `open` takes with no `version`, `version_unapproved` and `unapproved`, the header's
//! `opened_unapproved`, `contract`'s `in_force`, and a version defined after an approved one.

use std::sync::Arc;

use khive_pack_operation::OperationPack;
use khive_runtime::{
    AllowAllGate, KhiveRuntime, PackRegistry, RequestIdentity, RuntimeConfig, VerbRegistry,
    VerbRegistryBuilder,
};
use khive_storage::SqlStatement;
use khive_types::Pack;
use serde_json::{json, Value};

use khive_pack_forms as _;
use khive_pack_kg as _;

const TYPES: &str = "in-force-types";
const OFFICE: &str = "in-force-office";
const AUTHOR: &str = "type-author";
const APPROVER: &str = "approver-z";
const TYPE: &str = "permit";

const LONG_AGO: &str = "2001-01-01T00:00:00.000000Z";
const BEFORE: &str = "2019-06-01T00:00:00.000000Z";
const T1: &str = "2020-01-01T00:00:00.000000Z";
const BETWEEN: &str = "2020-06-01T00:00:00.000000Z";
const T2: &str = "2021-01-01T00:00:00.000000Z";
const AFTER: &str = "2022-01-01T00:00:00.000000Z";
const FUTURE: &str = "2999-01-01T00:00:00.000000Z";

fn caller(actor: &str, namespace: &str, visible: &[&str]) -> RequestIdentity {
    RequestIdentity {
        namespace: namespace.to_owned(),
        actor_id: Some(actor.to_owned()),
        visible_namespaces: visible.iter().map(|ns| (*ns).to_owned()).collect(),
        owned_namespaces: vec![namespace.to_owned()],
        ..Default::default()
    }
}

fn author() -> RequestIdentity {
    caller(AUTHOR, TYPES, &[OFFICE])
}

fn approver() -> RequestIdentity {
    caller(APPROVER, OFFICE, &[TYPES])
}

fn office() -> RequestIdentity {
    caller("preparer-1", OFFICE, &[TYPES])
}

/// Two slots and two steps; `review` is added from `reviewed` on, which changes every part.
fn permit(version: i64, approvers: Option<Value>, reviewed: bool) -> Value {
    let mut slots = vec![json!({"name": "clerk"})];
    let mut steps = vec![json!({"name": "sign", "by": "clerk", "outcome": true})];
    if reviewed {
        slots.push(json!({"name": "reviewer"}));
        steps.insert(0, json!({"name": "review", "by": "reviewer"}));
        steps[1]["after"] = json!(["review"]);
    }
    let mut definition = json!({"id": TYPE, "version": version, "slots": slots, "steps": steps});
    if let Some(mut approvers) = approvers {
        if reviewed && approvers.get("slot:reviewer").is_none() {
            approvers["slot:reviewer"] = json!(["auditor"]);
        }
        definition["approvers"] = approvers;
    }
    definition
}

fn auditors() -> Value {
    json!({"slot:clerk": ["auditor"], "outcome": ["auditor"]})
}

struct Store {
    registry: VerbRegistry,
    runtime: KhiveRuntime,
}

impl Store {
    fn new() -> Self {
        let packs = vec![
            "kg".to_owned(),
            "forms".to_owned(),
            OperationPack::NAME.to_owned(),
        ];
        let runtime = KhiveRuntime::new(RuntimeConfig {
            db_path: None,
            packs: packs.clone(),
            actor_id: Some(AUTHOR.to_owned()),
            ..RuntimeConfig::no_embeddings()
        })
        .expect("in-memory runtime without embedding services");
        let mut builder = VerbRegistryBuilder::new();
        builder.with_actor_id(Some(AUTHOR.to_owned()));
        builder.with_gate(Arc::new(AllowAllGate));
        PackRegistry::register_packs(&packs, runtime.clone(), &mut builder)
            .expect("the operation pack and the packs it requires are discovered");
        let registry = builder.build().expect("registry");
        registry
            .apply_schema_plans_with_map(&Default::default(), runtime.backend())
            .expect("pack schema installation");
        runtime.install_edge_rules(registry.all_edge_rules());
        Self { registry, runtime }
    }

    async fn dispatch(
        &self,
        who: RequestIdentity,
        verb: &str,
        mut params: Value,
    ) -> Result<Value, String> {
        if let Value::Object(map) = &mut params {
            map.insert("namespace".to_owned(), json!(who.namespace));
        }
        self.registry
            .dispatch_with_identity(verb, params, Some(who))
            .await
            .map_err(|error| error.to_string())
    }

    async fn call(&self, who: RequestIdentity, verb: &str, params: Value) -> Value {
        let shown = params.to_string();
        self.dispatch(who, verb, params)
            .await
            .unwrap_or_else(|e| panic!("{verb} {shown}: {e}"))
    }

    /// The call is refused with `code` and writes no operation.
    async fn refused(&self, who: RequestIdentity, verb: &str, params: Value, code: &str) -> String {
        let shown = params.to_string();
        let before = self.operations().await;
        let error = match self.dispatch(who, verb, params).await {
            Ok(reply) => panic!("{verb} {shown} was accepted: {reply}"),
            Err(error) => error,
        };
        assert!(error.contains(code), "{verb} {shown}: {error}");
        assert_eq!(self.operations().await, before, "{verb} {shown} wrote");
        error
    }

    async fn operations(&self) -> i64 {
        let mut reader = self.runtime.sql().reader().await.expect("sql reader");
        let row = reader
            .query_row(SqlStatement::new(
                "SELECT COUNT(*) AS count FROM operations",
                vec![],
            ))
            .await
            .expect("count operations")
            .expect("a count row");
        row.i64("count").expect("count")
    }

    async fn define(&self, definition: Value, effective_from: Option<&str>) -> Value {
        let mut params = json!({"document": {"operation_types": [definition]}});
        if let Some(at) = effective_from {
            params["effective_from"] = json!(at);
        }
        self.call(author(), "operation.define", params).await
    }

    /// The approver list of the office: the approver holds auditor and director.
    async fn list(&self) {
        self.call(
            office(),
            "operation.define",
            json!({"document": {"approver_list": {"version": 1, "approvers": [
                {"actor": APPROVER, "roles": ["auditor", "director"]}]}}}),
        )
        .await;
    }

    async fn contract(&self, version: i64, as_of: Option<&str>) -> Value {
        let mut params = json!({"type": TYPE, "version": version});
        if let Some(at) = as_of {
            params["as_of"] = json!(at);
        }
        self.call(office(), "operation.contract", params).await
    }

    async fn approve(&self, version: i64, part: &str, role: &str) -> Result<Value, String> {
        let contract = self.contract(version, None).await;
        let digest = part_of(&contract, part)["digest"].clone();
        self.dispatch(
            approver(),
            "operation.approve",
            json!({"type": TYPE, "version": version, "part": part, "part_digest": digest,
                "role": role}),
        )
        .await
    }

    /// Approves every part of `version` as `role`.
    async fn approve_all(&self, version: i64, role: &str) {
        let contract = self.contract(version, None).await;
        for part in contract["parts"].as_array().expect("parts") {
            let name = part["part"].as_str().expect("part name");
            self.approve(version, name, role)
                .await
                .unwrap_or_else(|e| panic!("approve {name} of version {version}: {e}"));
        }
        let read = self.contract(version, None).await;
        assert_eq!(read["approved"], true, "{read}");
    }

    async fn open(&self, params: Value) -> Value {
        let mut params = params;
        params["type"] = json!(TYPE);
        self.call(office(), "operation.open", params).await
    }

    async fn get(&self, operation: &Value) -> Value {
        self.call(
            office(),
            "operation.get",
            json!({"id": operation["operation_id"]}),
        )
        .await
    }
}

fn part_of<'a>(contract: &'a Value, name: &str) -> &'a Value {
    contract["parts"]
        .as_array()
        .unwrap_or_else(|| panic!("parts in {contract}"))
        .iter()
        .find(|part| part["part"] == json!(name))
        .unwrap_or_else(|| panic!("part {name} in {contract}"))
}

fn version_of(opened: &Value) -> i64 {
    opened["type"]["version"]
        .as_i64()
        .unwrap_or_else(|| panic!("type.version in {opened}"))
}

/// Versions 1 and 2 approved, effective from T1 and T2.
async fn two_approved_versions() -> Store {
    let store = Store::new();
    store.list().await;
    store
        .define(permit(1, Some(auditors()), false), Some(T1))
        .await;
    store.approve_all(1, "auditor").await;
    // Version 2 differs from version 1 in its version alone: it keeps every approval.
    let published = store
        .define(permit(2, Some(auditors()), false), Some(T2))
        .await;
    assert_eq!(
        published["published"][0]["effective_from"], T2,
        "{published}"
    );
    let second = store.contract(2, None).await;
    assert_eq!(second["approved"], true, "{second}");
    store
}

#[tokio::test]
async fn open_takes_the_version_in_force_at_as_of() {
    let store = two_approved_versions().await;

    let between = store.open(json!({"as_of": BETWEEN})).await;
    assert_eq!(version_of(&between), 1, "{between}");
    assert_eq!(between["as_of"], BETWEEN, "{between}");
    assert_eq!(between["opened_unapproved"], false, "{between}");
    let at_t2 = store.open(json!({"as_of": T2})).await;
    assert_eq!(version_of(&at_t2), 2, "{at_t2}");
    let after = store.open(json!({"as_of": AFTER})).await;
    assert_eq!(version_of(&after), 2, "{after}");
    // as_of defaults to the time of the call: observed_at does not pick the version.
    let observed = store.open(json!({"observed_at": BETWEEN})).await;
    assert_eq!(version_of(&observed), 2, "{observed}");
    let observed_then = store
        .open(json!({"observed_at": BETWEEN, "as_of": BETWEEN}))
        .await;
    assert_eq!(version_of(&observed_then), 1, "{observed_then}");
    let now = store.open(json!({})).await;
    assert_eq!(version_of(&now), 2, "{now}");

    // An operation opened under version 1 stays on it once version 2 is in force, and its
    // header keeps the time open read the version at.
    let held = store.get(&between).await;
    assert_eq!(version_of(&held), 1, "{held}");
    assert_eq!(held["opened_unapproved"], false, "{held}");
    assert_eq!(held["as_of"], BETWEEN, "{held}");
    let named = store.open(json!({"version": 1})).await;
    let named = store.get(&named).await;
    assert_eq!(named["as_of"], Value::Null, "{named}");

    let refusal = store
        .refused(
            office(),
            "operation.open",
            json!({"type": TYPE, "as_of": BEFORE}),
            "no_version_in_force",
        )
        .await;
    assert!(refusal.contains("v2"), "{refusal}");
}

/// Opened while version 1 is in force, an operation is read against version 1 after version 2
/// is published and approved.
#[tokio::test]
async fn later_reads_use_the_version_open_pinned() {
    let store = Store::new();
    store.list().await;
    store.define(permit(1, Some(auditors()), false), None).await;
    store.approve_all(1, "auditor").await;
    let opened = store.open(json!({})).await;
    assert_eq!(version_of(&opened), 1, "{opened}");

    store.define(permit(2, Some(auditors()), true), None).await;
    store.approve_all(2, "auditor").await;
    let later = store.open(json!({})).await;
    assert_eq!(version_of(&later), 2, "control: {later}");

    let held = store.get(&opened).await;
    assert_eq!(version_of(&held), 1, "{held}");
    // The header keeps the time the open read the version in force at: the time of the call.
    assert!(held["as_of"].is_string(), "{held}");
    assert_eq!(held["as_of"], opened["as_of"], "{held}");
    let conformed = store
        .call(
            office(),
            "operation.conform",
            json!({"operation": opened["operation_id"]}),
        )
        .await;
    assert_eq!(conformed["type"]["version"], 1, "{conformed}");
    let frontier = store
        .call(
            office(),
            "operation.frontier",
            json!({"operation": opened["operation_id"]}),
        )
        .await;
    assert!(
        !frontier.to_string().contains("\"review\""),
        "version 2's review step is not owed under version 1: {frontier}"
    );
}

/// A back-dated open of a type published now: observed_at does not pick the version, and the
/// same date named as as_of does.
#[tokio::test]
async fn a_back_dated_open_takes_the_version_in_force_now_unless_as_of_names_its_day() {
    let store = Store::new();
    store.define(permit(1, None, false), None).await;
    let opened = store.open(json!({"observed_at": LONG_AGO})).await;
    assert_eq!(version_of(&opened), 1, "{opened}");
    assert_eq!(opened["opened_unapproved"], true, "{opened}");
    assert_eq!(opened["opened_at"], LONG_AGO, "{opened}");
    store
        .refused(
            office(),
            "operation.open",
            json!({"type": TYPE, "observed_at": LONG_AGO, "as_of": LONG_AGO}),
            "no_version_in_force",
        )
        .await;
}

#[tokio::test]
async fn contract_gives_effective_from_and_in_force_at_as_of() {
    let store = two_approved_versions().await;
    let before = store.contract(1, Some(BEFORE)).await;
    assert_eq!(before["effective_from"], T1, "{before}");
    assert_eq!(before["in_force"], false, "{before}");
    assert_eq!(before["as_of"], BEFORE, "{before}");
    let at = store.contract(1, Some(T1)).await;
    assert_eq!(at["in_force"], true, "{at}");
    let second = store.contract(2, Some(BETWEEN)).await;
    assert_eq!(second["in_force"], false, "{second}");
    let later = store.contract(2, Some(AFTER)).await;
    assert_eq!(later["in_force"], true, "{later}");
}

/// A named version opens whatever its effective_from: version 2, approved and effective only in
/// the future, is not taken with no version and is opened when named.
#[tokio::test]
async fn a_named_approved_version_opens_before_it_takes_effect() {
    let store = Store::new();
    store.list().await;
    store
        .define(permit(1, Some(auditors()), false), Some(T1))
        .await;
    store.approve_all(1, "auditor").await;
    // Version 2 differs from version 1 in its version alone: it keeps every approval.
    store
        .define(permit(2, Some(auditors()), false), Some(FUTURE))
        .await;
    let second = store.contract(2, None).await;
    assert_eq!(second["approved"], true, "{second}");
    assert_eq!(second["in_force"], false, "{second}");

    let default = store.open(json!({})).await;
    assert_eq!(version_of(&default), 1, "{default}");
    let named = store.open(json!({"version": 2})).await;
    assert_eq!(version_of(&named), 2, "{named}");
    assert_eq!(named["opened_unapproved"], false, "{named}");
    let held = store.get(&named).await;
    assert_eq!(version_of(&held), 2, "{held}");
    assert_eq!(held["as_of"], Value::Null, "{held}");
}

#[tokio::test]
async fn a_named_version_without_approval_opens_only_with_unapproved() {
    let store = two_approved_versions().await;
    // Version 3 changes every part and names roles of its own.
    store
        .define(
            permit(
                3,
                Some(json!({"slot:clerk": ["auditor", "director"],
                    "slot:reviewer": ["director"], "outcome": ["auditor", "director"]})),
                true,
            ),
            None,
        )
        .await;
    let third = store.contract(3, None).await;
    assert_eq!(third["approved"], false, "{third}");
    assert_eq!(third["in_force"], false, "{third}");

    store
        .refused(
            office(),
            "operation.open",
            json!({"type": TYPE, "version": 3}),
            "version_unapproved",
        )
        .await;
    let opened = store.open(json!({"version": 3, "unapproved": true})).await;
    assert_eq!(version_of(&opened), 3, "{opened}");
    assert_eq!(opened["opened_unapproved"], true, "{opened}");
    assert!(opened.get("as_of").is_none(), "{opened}");
    let read = store.get(&opened).await;
    assert_eq!(read["opened_unapproved"], true, "{read}");
    let listed = store.call(office(), "operation.list", json!({})).await;
    assert!(
        listed.to_string().contains("\"opened_unapproved\":true"),
        "{listed}"
    );

    // Naming an approved version opens it whatever its effective_from.
    let first = store.open(json!({"version": 1})).await;
    assert_eq!(version_of(&first), 1, "{first}");
    assert_eq!(first["opened_unapproved"], false, "{first}");
    // With no version the newest version in force is taken, never version 3.
    let default = store.open(json!({})).await;
    assert_eq!(version_of(&default), 2, "{default}");

    // An approval of a part version 2 has counts only in a role version 2 allows for it.
    let director = store
        .approve(3, "outcome", "director")
        .await
        .expect_err("a role version 2 does not allow for outcome");
    assert!(director.contains("role_not_allowed"), "{director}");
    store
        .approve(3, "slot:reviewer", "director")
        .await
        .expect("a part version 2 does not have takes version 3's roles");
    store
        .approve(3, "slot:clerk", "auditor")
        .await
        .expect("slot:clerk as auditor");
    store
        .approve(3, "outcome", "auditor")
        .await
        .expect("outcome as auditor");
    let approved = store.contract(3, None).await;
    assert_eq!(approved["approved"], true, "{approved}");
    assert_eq!(approved["in_force"], true, "{approved}");
    let now = store.open(json!({})).await;
    assert_eq!(version_of(&now), 3, "{now}");
}

#[tokio::test]
async fn a_type_naming_no_approvers_opens_and_shows_no_approval_stood_behind_it() {
    let store = Store::new();
    store.list().await;
    store.define(permit(1, None, false), Some(T1)).await;
    let opened = store.open(json!({})).await;
    assert_eq!(version_of(&opened), 1, "{opened}");
    assert_eq!(opened["opened_unapproved"], true, "{opened}");
    let read = store.get(&opened).await;
    assert_eq!(read["opened_unapproved"], true, "{read}");
    let named = store.open(json!({"version": 1})).await;
    assert_eq!(named["opened_unapproved"], true, "{named}");
    let contract = store.contract(1, None).await;
    assert_eq!(contract["in_force"], true, "{contract}");

    // A later version naming approvers is not taken until it is approved.
    store
        .define(permit(2, Some(auditors()), true), Some(T2))
        .await;
    let still = store.open(json!({})).await;
    assert_eq!(version_of(&still), 1, "{still}");
    store.approve_all(2, "auditor").await;
    let approved = store.open(json!({})).await;
    assert_eq!(version_of(&approved), 2, "{approved}");
    assert_eq!(approved["opened_unapproved"], false, "{approved}");
    // Before version 2 takes effect, version 1 is still the one in force.
    let earlier = store.open(json!({"as_of": BETWEEN})).await;
    assert_eq!(version_of(&earlier), 1, "{earlier}");

    // A version naming no approvers after one that does is in force nowhere.
    store.define(permit(3, None, false), None).await;
    let third = store.contract(3, None).await;
    assert_eq!(third["in_force"], false, "{third}");
    let default = store.open(json!({})).await;
    assert_eq!(version_of(&default), 2, "{default}");
    store
        .refused(
            office(),
            "operation.open",
            json!({"type": TYPE, "version": 3}),
            "version_unapproved",
        )
        .await;
}

#[tokio::test]
async fn types_moved_into_an_empty_store_arrive_without_their_approvals() {
    let source = two_approved_versions().await;
    drop(source);
    let store = Store::new();
    store.list().await;
    store
        .define(permit(1, Some(auditors()), false), Some(T1))
        .await;
    let contract = store.contract(1, None).await;
    assert_eq!(contract["approved"], false, "{contract}");
    let refusal = store
        .refused(
            office(),
            "operation.open",
            json!({"type": TYPE}),
            "no_version_in_force",
        )
        .await;
    assert!(refusal.contains("v1, not approved"), "{refusal}");
    let opened = store.open(json!({"version": 1, "unapproved": true})).await;
    assert_eq!(opened["opened_unapproved"], true, "{opened}");
}

#[tokio::test]
async fn open_refuses_as_of_and_unapproved_out_of_place() {
    let store = two_approved_versions().await;
    for (params, says) in [
        (json!({"type": TYPE, "version": 1, "as_of": T1}), "as_of"),
        (json!({"type": TYPE, "unapproved": true}), "unapproved"),
        (
            json!({"type": TYPE, "version": 1, "unapproved": "yes"}),
            "unapproved",
        ),
        (json!({"as_of": T1}), "as_of"),
        (json!({"type": TYPE, "as_of": "not a time"}), "as_of"),
    ] {
        store
            .refused(office(), "operation.open", params, says)
            .await;
    }
}

/// An operation of a type that says an approval stood behind its version imports only where that
/// version is approved. Control: the same operation saying true, and an operation of an approved
/// version saying false, import as written.
#[tokio::test]
async fn an_unproven_opened_unapproved_false_does_not_import() {
    let store = two_approved_versions().await;
    store.define(permit(3, Some(auditors()), true), None).await;
    store.open(json!({"version": 3, "unapproved": true})).await;
    store.open(json!({"version": 1})).await;
    let exported = store
        .call(office(), "operation.export_records", json!({}))
        .await;
    let of_version = |version: i64| {
        exported["operations"]
            .as_array()
            .expect("operations")
            .iter()
            .find(|operation| operation["definition"]["version"] == json!(version))
            .unwrap_or_else(|| panic!("an operation of version {version} in {exported}"))
            .clone()
    };
    let document = |mut operation: Value, flag: bool, suffix: &str| {
        let id = operation["operation_id"].as_str().expect("id").to_owned();
        operation["operation_id"] = json!(format!("{id}-{suffix}"));
        operation["opened_unapproved"] = json!(flag);
        json!({"document": {"format": exported["format"], "operations": [operation]}})
    };
    let refused = store
        .refused(
            office(),
            "operation.import_records",
            document(of_version(3), false, "claimed"),
            "opened_unapproved_unproven",
        )
        .await;
    assert!(refused.contains("v3"), "{refused}");
    store
        .call(
            office(),
            "operation.import_records",
            document(of_version(3), true, "held"),
        )
        .await;
    store
        .call(
            office(),
            "operation.import_records",
            document(of_version(1), false, "approved"),
        )
        .await;
}

/// A version published again with the same definition answers as already published, with the time
/// it takes effect from as stored; given another time, it is refused and keeps its own.
#[tokio::test]
async fn the_same_version_published_again_keeps_its_effective_from() {
    let store = Store::new();
    store.list().await;
    store
        .define(permit(1, Some(auditors()), false), Some(T1))
        .await;
    for effective_from in [None, Some(T1)] {
        let again = store
            .define(permit(1, Some(auditors()), false), effective_from)
            .await;
        assert_eq!(again["published"], json!([]), "{again}");
        assert_eq!(
            again["already_published"][0]["effective_from"], T1,
            "{again}"
        );
    }
    let refused = store
        .refused(
            author(),
            "operation.define",
            json!({"document": {"operation_types": [permit(1, Some(auditors()), false)]},
                "effective_from": T2}),
            "version_conflict",
        )
        .await;
    assert!(refused.contains(T1) && refused.contains(T2), "{refused}");
    let contract = store.contract(1, None).await;
    assert_eq!(contract["effective_from"], T1, "{contract}");
}

/// `open` takes the greatest version in force, whatever the order of their effective times:
/// version 2 starts before version 1, and once both are in force version 2 is taken.
#[tokio::test]
async fn open_takes_the_greatest_version_in_force_whatever_their_start() {
    let store = Store::new();
    store.list().await;
    store
        .define(permit(1, Some(auditors()), false), Some(T2))
        .await;
    store.approve_all(1, "auditor").await;
    // Version 2 differs from version 1 in its version alone, and starts earlier.
    store
        .define(permit(2, Some(auditors()), false), Some(T1))
        .await;
    let second = store.contract(2, None).await;
    assert_eq!(second["approved"], true, "{second}");

    let between = store.open(json!({"as_of": BETWEEN})).await;
    assert_eq!(version_of(&between), 2, "{between}");
    let after = store.open(json!({"as_of": AFTER})).await;
    assert_eq!(version_of(&after), 2, "both versions are in force: {after}");
    let now = store.open(json!({})).await;
    assert_eq!(version_of(&now), 2, "{now}");
    store
        .refused(
            office(),
            "operation.open",
            json!({"type": TYPE, "as_of": BEFORE}),
            "no_version_in_force",
        )
        .await;
}

/// Versions 1 and 2 approved, T1 before T2: version 1 defined again to start after T2 is refused,
/// and `open` after that time still takes version 2.
#[tokio::test]
async fn a_held_version_cannot_be_moved_past_a_later_one() {
    let store = two_approved_versions().await;
    store
        .refused(
            author(),
            "operation.define",
            json!({"document": {"operation_types": [permit(1, Some(auditors()), false)]},
                "effective_from": AFTER}),
            "version_conflict",
        )
        .await;
    let first = store.contract(1, None).await;
    assert_eq!(first["effective_from"], T1, "{first}");
    let after = store.open(json!({"as_of": AFTER})).await;
    assert_eq!(version_of(&after), 2, "{after}");
}

/// A version bringing back version 1's bytes after version 2 changed every part is asked again:
/// version 1's approvals do not carry past version 2, and `open` keeps taking version 2 until
/// version 3 is approved.
#[tokio::test]
async fn bytes_brought_back_after_a_later_version_changed_them_are_asked_again() {
    let store = Store::new();
    store.list().await;
    store
        .define(permit(1, Some(auditors()), false), Some(T1))
        .await;
    store.approve_all(1, "auditor").await;
    store
        .define(permit(2, Some(auditors()), true), Some(T2))
        .await;
    store.approve_all(2, "auditor").await;
    store
        .define(permit(3, Some(auditors()), false), Some(AFTER))
        .await;
    let third = store.contract(3, None).await;
    let first = store.contract(1, None).await;
    assert_eq!(
        part_of(&third, "slot:clerk")["digest"],
        part_of(&first, "slot:clerk")["digest"],
        "version 3 has version 1's bytes"
    );
    assert_eq!(third["approved"], false, "{third}");
    assert_eq!(third["in_force"], false, "{third}");
    assert_eq!(
        part_of(&third, "slot:clerk")["approvals"],
        json!([]),
        "{third}"
    );
    let now = store.open(json!({})).await;
    assert_eq!(version_of(&now), 2, "{now}");

    store.approve_all(3, "auditor").await;
    let now = store.open(json!({})).await;
    assert_eq!(version_of(&now), 3, "{now}");
}

/// An approval carries from the newest approved version below, an unapproved version between them
/// aside: version 3 with version 1's bytes keeps version 1's approvals while version 2, which
/// changed them, is not approved.
#[tokio::test]
async fn approvals_carry_from_the_newest_approved_version_below() {
    let store = Store::new();
    store.list().await;
    store
        .define(permit(1, Some(auditors()), false), Some(T1))
        .await;
    store.approve_all(1, "auditor").await;
    store
        .define(permit(2, Some(auditors()), true), Some(T2))
        .await;
    let second = store.contract(2, None).await;
    assert_eq!(second["approved"], false, "{second}");
    store
        .define(permit(3, Some(auditors()), false), Some(AFTER))
        .await;
    let third = store.contract(3, None).await;
    assert_eq!(third["approved"], true, "{third}");
    let now = store.open(json!({})).await;
    assert_eq!(version_of(&now), 3, "{now}");
}

/// A version-only republish, a new version number with an effective_from of its own, is approved
/// with no approve call, and `contract` names who published each version and when.
#[tokio::test]
async fn a_version_only_republish_keeps_its_approvals_and_names_who_set_its_date() {
    let store = two_approved_versions().await;
    store
        .define(permit(3, Some(auditors()), false), Some(AFTER))
        .await;
    let third = store.contract(3, None).await;
    assert_eq!(third["approved"], true, "{third}");
    assert_eq!(third["effective_from"], AFTER, "{third}");
    assert_eq!(third["effective_from_set"]["by"], AUTHOR, "{third}");
    assert!(third["effective_from_set"]["at"].is_string(), "{third}");
    let first = store.contract(1, None).await;
    assert_eq!(first["effective_from_set"]["by"], AUTHOR, "{first}");
    assert!(
        first["effective_from_set"]["at"].as_str() <= third["effective_from_set"]["at"].as_str(),
        "{first} {third}"
    );
    let now = store.open(json!({})).await;
    assert_eq!(version_of(&now), 3, "{now}");
}

#[tokio::test]
async fn records_documents_carry_opened_unapproved() {
    let store = two_approved_versions().await;
    store.define(permit(3, Some(auditors()), true), None).await;
    store.open(json!({"version": 3, "unapproved": true})).await;
    store.open(json!({"version": 1})).await;
    store.call(office(), "operation.open", json!({})).await;
    let exported = store
        .call(office(), "operation.export_records", json!({}))
        .await;
    let mut flags: Vec<Value> = exported["operations"]
        .as_array()
        .unwrap_or_else(|| panic!("operations in {exported}"))
        .iter()
        .map(|operation| operation["opened_unapproved"].clone())
        .collect();
    flags.sort_by_key(Value::to_string);
    assert_eq!(
        flags,
        vec![json!(false), json!(null), json!(true)],
        "{exported}"
    );

    // A flag on an operation of no type does not import.
    let mut document = exported.clone();
    for operation in document["operations"].as_array_mut().expect("operations") {
        operation["operation_id"] = json!(format!(
            "{}-copy",
            operation["operation_id"].as_str().expect("id")
        ));
        if operation["definition"].is_null() {
            operation["opened_unapproved"] = json!(true);
        }
    }
    store
        .refused(
            office(),
            "operation.import_records",
            json!({"document": document}),
            "opened_unapproved",
        )
        .await;
}
