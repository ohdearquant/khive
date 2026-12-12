//! `operation.check` and the order of a fact after a step (ADR-222 Amendment 7), run against an
//! in-memory store. The study enrolment of #6892 section 4.8 (fixture C) declares that its
//! eligibility fact is recorded after the consent is signed.

use khive_pack_operation::OperationPack;
use khive_runtime::{
    runtime_error_value, DomainDisposition, KhiveRuntime, PackRegistry, RequestIdentity,
    RuntimeConfig, VerbRegistry, VerbRegistryBuilder,
};
use khive_storage::{SqlStatement, SqlValue};
use khive_types::Pack;
use serde_json::{json, Value};

use khive_pack_forms as _;
use khive_pack_kg as _;

const TYPES: &str = "study-types";
const SITE: &str = "site-1";
const ELIGIBLE: &str = "eligibility";
const BY_AGE: &str = "representative-required-by-age";
const CANNOT_READ: &str = "participant-cannot-read";
const CONSENT: &str = "participant-signs-consent";
const REPRESENTATIVE: &str = "representative-signs-consent";
const WITHDRAWN: &str = "consent-withdrawn";

/// The time a record is observed, one day apart.
fn day(n: u32) -> String {
    format!("2030-01-{n:02}T09:00:00Z")
}

/// The same time as the pack writes it back.
fn shown(n: u32) -> String {
    format!("2030-01-{n:02}T09:00:00.000000Z")
}

fn author() -> RequestIdentity {
    RequestIdentity {
        namespace: TYPES.to_owned(),
        actor_id: Some("type-author".to_owned()),
        ..Default::default()
    }
}

fn site() -> RequestIdentity {
    RequestIdentity {
        namespace: "local".to_owned(),
        actor_id: Some(SITE.to_owned()),
        visible_namespaces: vec![TYPES.to_owned()],
        ..Default::default()
    }
}

struct Store {
    registry: VerbRegistry,
    _runtime: KhiveRuntime,
}

impl Store {
    async fn new() -> Self {
        let packs = vec![
            "kg".to_owned(),
            "forms".to_owned(),
            OperationPack::NAME.to_owned(),
        ];
        let runtime = KhiveRuntime::new(RuntimeConfig {
            db_path: None,
            packs: packs.clone(),
            actor_id: Some(SITE.to_owned()),
            ..RuntimeConfig::no_embeddings()
        })
        .expect("in-memory runtime without embedding services");
        let mut builder = VerbRegistryBuilder::new();
        builder.with_actor_id(Some(SITE.to_owned()));
        PackRegistry::register_packs(&packs, runtime.clone(), &mut builder)
            .expect("the operation pack and the packs it requires are discovered");
        let registry = builder.build().expect("registry");
        registry
            .apply_schema_plans_with_map(&Default::default(), runtime.backend())
            .expect("pack schema installation");
        runtime.install_edge_rules(registry.all_edge_rules());
        let store = Self {
            registry,
            _runtime: runtime,
        };
        store.load_fields().await;
        store
    }

    async fn dispatch(
        &self,
        identity: RequestIdentity,
        verb: &str,
        mut params: Value,
    ) -> Result<Value, Value> {
        if identity.namespace == TYPES {
            params["namespace"] = json!(TYPES);
        }
        self.registry
            .dispatch_with_identity(verb, params, Some(identity))
            .await
            .map_err(|error| runtime_error_value(error, DomainDisposition::NotCommitted))
    }

    async fn call(&self, identity: RequestIdentity, verb: &str, params: Value) -> Value {
        self.dispatch(identity, verb, params.clone())
            .await
            .unwrap_or_else(|error| panic!("{verb} {params}: {error}"))
    }

    async fn refused(&self, identity: RequestIdentity, verb: &str, params: Value) -> Value {
        match self.dispatch(identity, verb, params.clone()).await {
            Ok(reply) => panic!("{verb} {params} was accepted: {reply}"),
            Err(error) => error,
        }
    }

    /// Loads the fields the types take as facts, in the type namespace.
    async fn load_fields(&self) {
        let fields = [ELIGIBLE, BY_AGE, CANNOT_READ];
        let items: Vec<Value> = fields
            .iter()
            .enumerate()
            .map(|(i, name)| {
                json!({"label": name, "page": 1, "order": i + 1, "item_kind": "text",
                    "filled_by": "investigator", "about": "investigator", "field": name})
            })
            .collect();
        let definitions: Vec<Value> = fields
            .iter()
            .map(|name| {
                json!({"name": name, "definition": format!("Whether {name} holds."), "value_type": "text"})
            })
            .collect();
        let loaded = self
            .call(
                author(),
                "forms.load",
                json!({"document": {
                    "form_id": "ENROL-1",
                    "revision": "2030-01",
                    "title": "Form ENROL-1",
                    "source": {"url": "https://forms.example/ENROL-1.pdf", "sha256": "7".repeat(64)},
                    "terms": {"kinds": ["person"], "roles": ["investigator"]},
                    "subjects": [{"id": "investigator", "kind": "person", "role": "investigator"}],
                    "fields": definitions,
                    "items": items,
                }}),
            )
            .await;
        assert_eq!(loaded["loaded"], true, "{loaded}");
    }

    async fn define(&self, type_: Value) -> Value {
        self.call(
            author(),
            "operation.define",
            json!({"document": {"operation_types": [type_]}}),
        )
        .await
    }

    async fn open(&self, type_id: &str, bindings: Value) -> String {
        let opened = self
            .call(
                site(),
                "operation.open",
                json!({"type": type_id, "bindings": bindings}),
            )
            .await;
        opened["operation_id"]
            .as_str()
            .expect("operation id")
            .to_owned()
    }

    async fn enrol(&self) -> String {
        self.open(
            "study-enrolment",
            json!({
                "participant": person("p1"),
                "investigator": person("inv-1"),
                "site": person(SITE),
                "study": {"kind": "study", "key": "study-1"},
            }),
        )
        .await
    }

    async fn record(&self, operation: &str, items: Value) -> Value {
        self.record_as(site(), operation, items).await
    }

    async fn record_as(&self, identity: RequestIdentity, operation: &str, items: Value) -> Value {
        self.call(
            identity,
            "operation.record",
            json!({"operation": operation, "items": items}),
        )
        .await
    }

    /// Removes the operation's actor rows, as a store from before ADR-222 Amendment 11 holds
    /// none.
    async fn forget_actors(&self, operation: &str) {
        let mut writer = self._runtime.sql().writer().await.expect("sql writer");
        for statement in [
            SqlStatement::new("DROP TRIGGER operation_record_actors_no_delete", vec![]),
            SqlStatement::new(
                "DELETE FROM operation_record_actors WHERE operation_id = ?1",
                vec![SqlValue::Text(operation.to_owned())],
            ),
        ] {
            writer.execute(statement).await.expect("forget actor rows");
        }
    }

    /// The findings of `operation.check` as of a day after every record, with `extra` params.
    async fn check(&self, operation: &str, extra: Value) -> Vec<Value> {
        let mut params = json!({"operation": operation, "as_of": day(9)});
        if let (Value::Object(params), Value::Object(extra)) = (&mut params, extra) {
            params.extend(extra);
        }
        let reply = self.call(site(), "operation.check", params).await;
        reply["findings"]
            .as_array()
            .unwrap_or_else(|| panic!("findings: {reply}"))
            .clone()
    }

    async fn frontier(&self, operation: &str) -> Value {
        self.call(
            site(),
            "operation.frontier",
            json!({"operation": operation, "as_of": day(9)}),
        )
        .await
    }
}

fn person(key: &str) -> Value {
    json!({"kind": "person", "key": key})
}

/// Fixture C with the facts it reads declared, the eligibility fact recorded after `after`
/// when given, and a status word that reopens the participant's consent.
fn study_type(after: Option<Value>) -> Value {
    let fixture: Value = serde_json::from_str(include_str!("fixtures/domain-study-enrolment.json"))
        .expect("fixture C");
    let mut type_ = fixture["document"]["operation_types"][0].clone();
    let mut eligible = json!({"field": ELIGIBLE, "json_type": "boolean"});
    if let Some(after) = after {
        eligible["after"] = after;
    }
    type_["facts"] = json!([
        eligible,
        {"field": BY_AGE, "json_type": "boolean"},
        {"field": CANNOT_READ, "json_type": "boolean"},
    ]);
    type_["status_words"] = json!([WITHDRAWN]);
    type_["reopens"] = json!({ "consent-withdrawn": [CONSENT] });
    type_
}

/// The eligibility fact is recorded after either consent step.
fn after_consent() -> Option<Value> {
    Some(json!([CONSENT, REPRESENTATIVE]))
}

fn eligible(key: &str, at: u32) -> Value {
    json!({"kind": "fact", "key": key, "field": ELIGIBLE, "value": true, "observed_at": day(at)})
}

fn act(key: &str, step: &str, at: u32) -> Value {
    json!({"kind": "act", "key": key, "step": step, "observed_at": day(at)})
}

#[tokio::test]
async fn a_typed_disagreement_keeps_equal_repetitions_and_the_step_that_read_each_value() {
    let store = Store::new().await;
    store.define(study_type(None)).await;
    let operation = store.enrol().await;
    let mut first = eligible("first", 1);
    first["change"] = json!("application");
    let mut consent = act("seen", CONSENT, 1);
    consent["change"] = json!("application");
    store.record(&operation, json!([first, consent])).await;
    store
        .record(&operation, json!([eligible("repeat", 2)]))
        .await;
    assert!(store.check(&operation, json!({})).await.is_empty());
    let mut correction = eligible("correction", 3);
    correction["value"] = json!(false);
    // A separate call reuses the first key after a record with no change.
    correction["change"] = json!("application");
    store.record(&operation, json!([correction])).await;
    let findings = store.check(&operation, json!({})).await;
    assert_eq!(findings.len(), 1, "{findings:?}");
    let finding = &findings[0];
    assert_eq!(finding["kind"], "values_differ");
    assert_eq!(finding["field"], ELIGIBLE);
    let values = finding["values"].as_array().unwrap();
    assert_eq!(values.len(), 3);
    assert_eq!(
        values[0]["documents"],
        json!([{
            "act": "seen", "step": CONSENT, "document": null, "document_type": null
        }])
    );
    assert_eq!(values[1]["key"], "repeat");
    assert_eq!(values[1]["documents"], json!([]));
    assert_eq!(values[2]["key"], "correction");
    assert_eq!(values[2]["change"], "application");
    assert_eq!(values[2]["documents"], json!([]));
    for (i, row) in values.iter().enumerate() {
        assert_eq!(row["value"], i != 2);
        assert_eq!(row["in_force"], i == 2);
        assert_eq!(row["observed_at"], shown(u32::try_from(i + 1).unwrap()));
        assert_eq!(row["recorded_by"], SITE);
        assert!(row["superseded_by"].is_null());
    }
    assert!(store
        .check(&operation, json!({"as_of": day(2)}))
        .await
        .is_empty());
}

#[tokio::test]
async fn differing_values_show_every_placement_in_order() {
    let store = Store::new().await;
    store
        .define(json!({
            "id": "permit", "version": 1, "slots": [{"name": "office"}],
            "steps": [
                {"name": "stamp", "by": "office", "act": "stamp"},
                {"name": "seal", "by": "office", "act": "stamp"},
                {"name": "issue", "by": "office", "after": ["stamp", "seal"], "outcome": true}
            ],
            "facts": [{"field": ELIGIBLE, "json_type": "boolean"}]
        }))
        .await;
    let operation = store
        .open("permit", json!({"office": person("clerk")}))
        .await;
    store
        .record(
            &operation,
            json!([
                {"kind": "act", "key": "s1", "act_type": "stamp", "by": "office",
                 "change": "c", "observed_at": day(1)},
                {"kind": "act", "key": "later", "step": "issue", "change": "c",
                 "observed_at": day(12)},
                {"kind": "fact", "key": "issued", "field": ELIGIBLE, "value": false,
                 "change": "c", "observed_at": day(1)}
            ]),
        )
        .await;
    store
        .record(&operation, json!([eligible("corrected", 2)]))
        .await;
    let findings = store.check(&operation, json!({})).await;
    assert_eq!(findings.len(), 1, "{findings:?}");
    assert_eq!(
        findings[0]["values"][0]["documents"],
        json!([
            {"act": "s1", "step": "stamp", "document": null, "document_type": null},
            {"act": "s1", "step": "seal", "document": null, "document_type": null}
        ])
    );
    assert_eq!(findings[0]["values"][1]["documents"], json!([]));
}

#[tokio::test]
async fn canonical_values_are_compared_within_each_field_and_identity() {
    let store = Store::new().await;
    store
        .define(json!({
            "id": "filing", "version": 1,
            "slots": [{"name": "first"}, {"name": "second"}],
            "steps": [{"name": "submit", "by": "first", "outcome": true}]
        }))
        .await;
    let id = store
        .open(
            "filing",
            json!({"first": person("p1"), "second": person("p2")}),
        )
        .await;
    let operation = id.as_str();
    let fact = |key: &str, who: &str, value: Value| {
        json!({
            "kind": "fact", "key": key, "field": "parcel", "identity": person(who),
            "value": value, "observed_at": day(1)
        })
    };
    store
        .record(
            operation,
            json!([
                fact("a1", "p1", json!([{"street": "A", "number": 3}])),
                fact("b1", "p2", json!([{"street": "B", "number": 4}])),
                fact("a2", "p1", json!([{"number": 3, "street": "A"}]))
            ]),
        )
        .await;
    let differences = |rows: Vec<Value>| {
        rows.into_iter()
            .filter(|f| f["kind"] == "values_differ")
            .collect::<Vec<_>>()
    };
    assert!(differences(store.check(operation, json!({})).await).is_empty());
    store
        .record(
            operation,
            json!([fact("a3", "p1", json!([{"number": "3", "street": "A"}]))]),
        )
        .await;
    let found = differences(store.check(operation, json!({})).await);
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0]["identity"], person("p1"));
    let values = found[0]["values"].as_array().unwrap();
    assert_eq!(values.len(), 3);
    assert_eq!(values[0]["key"], "a1");
    assert_eq!(values[1]["key"], "a2");
    assert_eq!(values[2]["key"], "a3");
}

/// Read the A18.1 record shape through the store before the writer admits placeholders.
#[tokio::test]
async fn a_placeholder_in_force_leaves_no_compared_value_in_force() {
    let store = Store::new().await;
    let opened = store.call(site(), "operation.open", json!({})).await;
    let operation = opened["operation_id"].as_str().unwrap();
    let mut writer = store._runtime.sql().writer().await.unwrap();
    for (sequence, amount, supersedes) in [(1, 120, None), (2, 150, Some(1)), (3, 0, Some(1))] {
        let mut payload = json!({"kind": "fact", "field": "fee", "value": amount});
        if sequence == 3 {
            payload["placeholder"] = json!(true);
        }
        let bytes = serde_json::to_vec(&payload).unwrap();
        writer
            .execute(SqlStatement::new(
                include_str!("../sql/record-import.sql"),
                vec![
                    SqlValue::Text(operation.to_owned()),
                    SqlValue::Integer(sequence),
                    SqlValue::Text("local".to_owned()),
                    SqlValue::Text("fact".to_owned()),
                    SqlValue::Text(format!("fee-{sequence}")),
                    SqlValue::Text(format!("blake3:{}", blake3::hash(&bytes).to_hex())),
                    SqlValue::Blob(bytes),
                    SqlValue::Integer(sequence),
                    SqlValue::Integer(sequence),
                    SqlValue::from_opt_i64(supersedes),
                ],
            ))
            .await
            .unwrap();
    }
    drop(writer);
    let facts = store
        .call(site(), "operation.facts", json!({"operation": operation}))
        .await;
    assert_eq!(facts["facts"][0]["sequence"], 3, "{facts}");
    let findings = store.check(operation, json!({})).await;
    let finding = findings
        .iter()
        .find(|f| f["kind"] == "values_differ")
        .unwrap();
    let values = finding["values"].as_array().unwrap();
    assert_eq!(values.len(), 2, "{finding}");
    assert_eq!(values[0]["value"], 120);
    assert_eq!(values[1]["value"], 150);
    assert_eq!(values[0]["superseded_by"], 2);
    for value in values {
        assert_eq!(value["in_force"], false);
        assert_eq!(value["recorded_by"], Value::Null);
        assert_eq!(value["documents"], json!([]));
    }
}

/// #6892 section 4.9 row 10, fixture C: an eligibility fact observed before the consent act
/// gives one finding, and the frontier is the one the same history gives with the fact
/// observed after the act.
#[tokio::test]
async fn an_eligibility_fact_before_consent_gives_one_finding_and_the_same_frontier() {
    let store = Store::new().await;
    store.define(study_type(after_consent())).await;
    let early = store.enrol().await;
    let early_records = store
        .record(
            &early,
            json!([eligible("eligible-1", 1), act("consent-1", CONSENT, 2)]),
        )
        .await;
    let late = store.enrol().await;
    let late_records = store
        .record(
            &late,
            json!([act("consent-1", CONSENT, 2), eligible("eligible-1", 3)]),
        )
        .await;

    let findings = store.check(&early, json!({})).await;
    assert_eq!(findings.len(), 1, "{findings:?}");
    let finding = &findings[0];
    assert_eq!(finding["kind"], "fact_before_step", "{finding}");
    assert_eq!(finding["field"], ELIGIBLE, "{finding}");
    assert_eq!(finding["step"], CONSENT, "{finding}");
    assert_eq!(finding["identity"], person("p1"), "{finding}");
    assert_eq!(finding["fact"]["key"], "eligible-1", "{finding}");
    assert_eq!(finding["fact"]["observed_at"], shown(1), "{finding}");
    assert_eq!(finding["act"]["observed_at"], shown(2), "{finding}");
    assert_eq!(finding["act"]["basis"], "observed", "{finding}");
    assert!(
        finding["act"]["sequence"].as_i64() > finding["fact"]["sequence"].as_i64(),
        "{finding}"
    );
    assert!(store.check(&late, json!({})).await.is_empty());

    let mut early = store.frontier(&early).await;
    let mut late = store.frontier(&late).await;
    // The two append orders give the same consent different record sequences.
    // Check both references before comparing the rest of the frontier.
    for (frontier, records) in [(&mut early, early_records), (&mut late, late_records)] {
        let act = records["recorded"]
            .as_array()
            .expect("record receipts")
            .iter()
            .find(|record| record["key"] == "consent-1")
            .expect("consent receipt");
        let consent = frontier["steps"]
            .as_array_mut()
            .expect("frontier steps")
            .iter_mut()
            .find(|step| step["step"] == CONSENT)
            .expect("consent step");
        let unit = consent["units"][0].as_object_mut().expect("consent unit");
        assert_eq!(unit.get("basis"), Some(&json!("recorded")));
        let expected = act["sequence"].as_i64().expect("consent sequence");
        assert_eq!(unit.remove("sequence"), Some(json!(expected)));
    }
    for key in ["complete", "items", "groups", "not_asked", "steps"] {
        assert_eq!(early[key], late[key], "{key}: {early} against {late}");
    }
    assert!(early.get("findings").is_none(), "{early}");
}

/// A finding names who recorded the fact and who recorded the act (ADR-222 A11.2).
#[tokio::test]
async fn a_finding_names_who_recorded_the_fact_and_who_recorded_the_act() {
    let clerk = |actor: &str| RequestIdentity {
        actor_id: Some(actor.to_owned()),
        ..site()
    };
    let store = Store::new().await;
    store.define(study_type(after_consent())).await;
    let operation = store.enrol().await;
    store
        .record_as(
            clerk("clerk-x"),
            &operation,
            json!([eligible("eligible-1", 1)]),
        )
        .await;
    store
        .record_as(
            clerk("clerk-y"),
            &operation,
            json!([act("consent-1", CONSENT, 2)]),
        )
        .await;
    let findings = store.check(&operation, json!({})).await;
    assert_eq!(findings.len(), 1, "{findings:?}");
    assert_eq!(
        findings[0]["fact"]["recorded_by"], "clerk-x",
        "{findings:?}"
    );
    assert_eq!(findings[0]["act"]["recorded_by"], "clerk-y", "{findings:?}");
}

/// Records from before ADR-222 Amendment 11 have no actor row and are named by no one.
#[tokio::test]
async fn a_finding_over_records_with_no_actor_row_names_no_one() {
    let store = Store::new().await;
    store.define(study_type(after_consent())).await;
    let operation = store.enrol().await;
    store
        .record(
            &operation,
            json!([eligible("eligible-1", 1), act("consent-1", CONSENT, 2)]),
        )
        .await;
    store.forget_actors(&operation).await;
    let findings = store.check(&operation, json!({})).await;
    assert_eq!(findings.len(), 1, "{findings:?}");
    assert!(findings[0]["fact"]["recorded_by"].is_null(), "{findings:?}");
    assert!(findings[0]["act"]["recorded_by"].is_null(), "{findings:?}");
    assert!(findings[0]["act"].is_object(), "{findings:?}");
}

#[tokio::test]
async fn a_fact_with_no_consent_act_names_no_act_until_one_is_recorded() {
    let store = Store::new().await;
    store.define(study_type(after_consent())).await;
    let operation = store.enrol().await;
    store
        .record(&operation, json!([eligible("eligible-1", 1)]))
        .await;
    let findings = store.check(&operation, json!({})).await;
    assert_eq!(findings.len(), 1, "{findings:?}");
    assert_eq!(findings[0]["step"], CONSENT, "{findings:?}");
    assert!(findings[0]["act"].is_null(), "{findings:?}");

    store
        .record(&operation, json!([act("consent-1", CONSENT, 2)]))
        .await;
    let findings = store.check(&operation, json!({})).await;
    assert_eq!(findings.len(), 1, "{findings:?}");
    assert_eq!(findings[0]["act"]["observed_at"], shown(2), "{findings:?}");
}

#[tokio::test]
async fn a_fact_and_an_act_observed_together_are_ordered_by_sequence() {
    let store = Store::new().await;
    store.define(study_type(after_consent())).await;
    let fact_first = store.enrol().await;
    store
        .record(
            &fact_first,
            json!([eligible("eligible-1", 1), act("consent-1", CONSENT, 1)]),
        )
        .await;
    let act_first = store.enrol().await;
    store
        .record(
            &act_first,
            json!([act("consent-1", CONSENT, 1), eligible("eligible-1", 1)]),
        )
        .await;
    let findings = store.check(&fact_first, json!({})).await;
    assert_eq!(findings.len(), 1, "{findings:?}");
    assert_eq!(findings[0]["act"]["observed_at"], shown(1), "{findings:?}");
    assert!(store.check(&act_first, json!({})).await.is_empty());
}

#[tokio::test]
async fn under_the_recorded_basis_a_fact_recorded_after_the_act_is_in_order() {
    let store = Store::new().await;
    store.define(study_type(after_consent())).await;
    let operation = store.enrol().await;
    store
        .record(&operation, json!([act("consent-1", CONSENT, 2)]))
        .await;
    store
        .record(&operation, json!([eligible("eligible-1", 1)]))
        .await;
    let observed = store.check(&operation, json!({})).await;
    assert_eq!(observed.len(), 1, "{observed:?}");
    assert_eq!(observed[0]["act"]["basis"], "observed", "{observed:?}");
    let recorded = store.check(&operation, json!({"basis": "recorded"})).await;
    assert!(recorded.is_empty(), "{recorded:?}");
}

#[tokio::test]
async fn a_consent_act_voided_after_the_fact_is_not_compared() {
    let store = Store::new().await;
    store.define(study_type(after_consent())).await;
    let operation = store.enrol().await;
    store
        .record(
            &operation,
            json!([
                act("consent-1", CONSENT, 1),
                eligible("eligible-1", 2),
                {"kind": "observation", "key": "withdrawn-1", "word": WITHDRAWN,
                 "producer": "site", "observed_at": day(3)},
                act("consent-2", CONSENT, 4)
            ]),
        )
        .await;
    let findings = store.check(&operation, json!({})).await;
    assert_eq!(findings.len(), 1, "{findings:?}");
    assert_eq!(findings[0]["act"]["observed_at"], shown(4), "{findings:?}");

    // Before the withdrawal the first act stands and the fact is in order.
    let before = store.check(&operation, json!({"as_of": day(2)})).await;
    assert!(before.is_empty(), "{before:?}");
}

/// A unit a rule skips or does not activate is not compared: with a representative required,
/// the participant's consent is skipped and the representative's consent is the one read.
#[tokio::test]
async fn a_step_a_rule_skips_or_does_not_activate_gives_no_finding() {
    let store = Store::new().await;
    store.define(study_type(after_consent())).await;
    let by_age = json!({"kind": "fact", "key": "by-age-1", "field": BY_AGE, "value": true,
        "observed_at": day(1)});
    let represented = store.enrol().await;
    store
        .record(
            &represented,
            json!([
                {"kind": "binding", "key": "bind-rep", "slot": "legal-representative",
                 "identity": person("rep-1"), "observed_at": day(1)},
                by_age,
                act("rep-consent-1", REPRESENTATIVE, 2),
                eligible("eligible-1", 3)
            ]),
        )
        .await;
    assert!(store.check(&represented, json!({})).await.is_empty());

    // Without the representative's act, the representative's unit gives the finding, and the
    // skipped participant still gives none.
    let unsigned = store.enrol().await;
    store
        .record(
            &unsigned,
            json!([
                {"kind": "binding", "key": "bind-rep", "slot": "legal-representative",
                 "identity": person("rep-1"), "observed_at": day(1)},
                by_age,
                eligible("eligible-1", 3)
            ]),
        )
        .await;
    let findings = store.check(&unsigned, json!({})).await;
    assert_eq!(findings.len(), 1, "{findings:?}");
    assert_eq!(findings[0]["step"], REPRESENTATIVE, "{findings:?}");
    assert!(findings[0]["act"].is_null(), "{findings:?}");
}

/// A step asked per a repeating slot: a fact about one identity is compared with that
/// identity's unit alone, and a fact about the operation with every unit.
#[tokio::test]
async fn a_fact_about_one_signer_is_compared_with_that_signers_unit_alone() {
    let store = Store::new().await;
    store
        .define(json!({
            "id": "co-signing",
            "version": 1,
            "slots": [{"name": "signer", "repeats": true}, {"name": "office"}],
            "steps": [
                {"name": "sign", "by": "signer", "act": "sign"},
                {"name": "approve", "by": "office", "after": ["sign"], "outcome": true}
            ],
            "facts": [
                {"field": ELIGIBLE, "json_type": "boolean", "after": ["sign"]},
                {"field": ELIGIBLE, "slot": "signer", "json_type": "boolean", "after": ["sign"]}
            ]
        }))
        .await;
    let operation = store
        .open(
            "co-signing",
            json!({"signer": [person("s1"), person("s2")], "office": person("o1")}),
        )
        .await;
    let about = |key: &str, who: &str| {
        json!({"kind": "fact", "key": key, "field": ELIGIBLE, "value": true,
            "identity": person(who), "observed_at": day(2)})
    };
    store
        .record(
            &operation,
            json!([
                {"kind": "act", "key": "sign-s1", "step": "sign", "identity": person("s1"),
                 "observed_at": day(1)},
                about("eligible-s1", "s1"),
                about("eligible-s2", "s2"),
                eligible("eligible-op", 3)
            ]),
        )
        .await;
    let findings = store.check(&operation, json!({})).await;
    let named: Vec<(&str, &Value)> = findings
        .iter()
        .map(|finding| {
            (
                finding["fact"]["key"].as_str().expect("fact key"),
                &finding["identity"],
            )
        })
        .collect();
    assert_eq!(
        named,
        vec![
            ("eligible-s2", &person("s2")),
            ("eligible-op", &person("s2"))
        ],
        "{findings:?}"
    );
    assert!(findings.iter().all(|finding| finding["act"].is_null()));
}

#[tokio::test]
async fn define_refuses_an_after_naming_an_unknown_step_none_or_one_twice() {
    let store = Store::new().await;
    let cases = [
        (
            json!(["no-such-step"]),
            "unknown_step",
            "after step no-such-step",
        ),
        (json!([]), "invalid_document", "an empty after"),
        (json!([CONSENT, CONSENT]), "invalid_document", "twice"),
    ];
    for (after, code, text) in cases {
        let refused = store
            .refused(
                author(),
                "operation.define",
                json!({"document": {"operation_types": [study_type(Some(after))]}}),
            )
            .await;
        let message = refused.to_string();
        assert!(message.contains(code), "{code}: {message}");
        assert!(message.contains(text), "{code}: {message}");
    }
}

#[tokio::test]
async fn check_over_a_type_is_refused_until_it_is_built() {
    let store = Store::new().await;
    store.define(study_type(after_consent())).await;
    let operation = store.enrol().await;
    let refused = store
        .refused(
            site(),
            "operation.check",
            json!({"operation": operation, "type": "study-enrolment"}),
        )
        .await;
    let message = refused["message"].as_str().unwrap_or_default();
    assert!(
        message.starts_with("invalid input: operation.check: unknown parameter \"type\""),
        "{refused}"
    );
}

/// A caller scoped to a namespace that does not hold the operation (an explicit `namespace=`
/// reads that one namespace alone) is refused as not found and reads no finding; the site that
/// recorded it reads one, past the ninth day.
#[tokio::test]
async fn check_by_a_caller_who_cannot_see_the_operation_is_refused() {
    let store = Store::new().await;
    store.define(study_type(after_consent())).await;
    let operation = store.enrol().await;
    store
        .record(
            &operation,
            json!([eligible("eligible-1", 10), act("consent-1", CONSENT, 11)]),
        )
        .await;
    let outsider = RequestIdentity {
        namespace: "elsewhere".to_owned(),
        actor_id: Some("outsider".to_owned()),
        visible_namespaces: vec![TYPES.to_owned()],
        ..Default::default()
    };
    let refused = store
        .refused(
            outsider,
            "operation.check",
            json!({"operation": operation, "as_of": day(12), "namespace": "elsewhere"}),
        )
        .await;
    let message = refused["message"].as_str().unwrap_or_default();
    assert!(message.contains("not found"), "{refused}");
    assert!(refused.get("findings").is_none(), "{refused}");
    assert!(!refused.to_string().contains("eligible-1"), "{refused}");

    let reply = store
        .call(
            site(),
            "operation.check",
            json!({"operation": operation, "as_of": day(12)}),
        )
        .await;
    let findings = reply["findings"].as_array().expect("findings");
    assert!(reply.get("type_checks").is_none(), "{reply}");
    assert_eq!(findings.len(), 1, "{reply}");
    assert_eq!(findings[0]["fact"]["observed_at"], shown(10), "{reply}");
}

/// A call that names neither the operation nor a type is refused (ADR-222 A9.7).
#[tokio::test]
async fn check_naming_neither_operation_nor_type_is_refused() {
    let store = Store::new().await;
    let refused = store.refused(site(), "operation.check", json!({})).await;
    let message = refused["message"].as_str().unwrap_or_default();
    assert!(message.starts_with("invalid input: "), "{refused}");
    assert!(message.contains("operation"), "{refused}");
}

#[tokio::test]
async fn a_type_without_after_keeps_its_bytes_and_one_with_after_does_not_share_them() {
    let store = Store::new().await;
    let first = store.define(study_type(None)).await;
    let again = store.define(study_type(None)).await;
    assert_eq!(
        again["already_published"][0]["digest"], first["published"][0]["digest"],
        "{again}"
    );
    let mut ordered = study_type(after_consent());
    ordered["version"] = json!(2);
    let mut plain = study_type(None);
    plain["version"] = json!(3);
    let ordered = store.define(ordered).await;
    let plain = store.define(plain).await;
    assert_ne!(
        ordered["published"][0]["digest"], plain["published"][0]["digest"],
        "after is in the bytes"
    );
}

/// Untyped checks retain every selected missing fact in the selected history order.
#[tokio::test]
async fn untyped_check_reads_fields_and_selected_history_in_the_operation_namespace() {
    let store = Store::new().await;
    store.call(site(), "forms.load", json!({"document": {
        "form_id": "parcel-form", "revision": "1", "title": "Parcel",
        "source": {"url": "https://forms.example/parcel.pdf", "sha256": "a".repeat(64)},
        "fields": [{"name": "parcel", "definition": "The parcel", "value_type": "text", "aliases": ["lot"]}],
        "items": [{"label": "Parcel", "page": 1, "order": 1, "item_kind": "text", "relation": "states", "field": "parcel"}]
    }})).await;
    let opened = store.call(site(), "operation.open", json!({})).await;
    let operation = opened["operation_id"].as_str().unwrap();
    store
        .record(
            operation,
            json!([
                {"kind":"fact", "key":"late", "field":"unknown", "value":1, "observed_at":day(3)},
                {"kind":"fact", "key":"early", "field":"unknown", "value":2, "observed_at":day(1)},
                {"kind":"fact", "key":"known", "field":"parcel", "value":"A", "observed_at":day(2)},
                {"kind":"fact", "key":"alias", "field":"lot", "value":"B", "observed_at":day(2)}
            ]),
        )
        .await;
    let observed = store
        .call(
            site(),
            "operation.check",
            json!({"operation":operation, "as_of":day(2)}),
        )
        .await;
    assert_eq!(observed["type"], Value::Null, "{observed}");
    assert_eq!(observed["namespace"], "local", "{observed}");
    assert_eq!(observed["type_checks"], "not_assessed", "{observed}");
    assert_eq!(observed["basis"], "observed", "{observed}");
    assert_eq!(observed["records_applied"], 3, "{observed}");
    assert_eq!(
        observed["findings"].as_array().unwrap().len(),
        1,
        "{observed}"
    );
    let finding = &observed["findings"][0];
    assert_eq!(finding["kind"], "field_not_loaded");
    assert_eq!(finding["field"], "unknown");
    assert_eq!(finding["fact"]["key"], "early");
    assert_eq!(finding["fact"]["sequence"], 2);
    assert_eq!(finding["fact"]["observed_at"], shown(1));
    assert_eq!(finding["fact"]["recorded_by"], SITE);
    let all = store
        .call(
            site(),
            "operation.check",
            json!({"operation":operation, "as_of":day(4)}),
        )
        .await;
    assert_eq!(all["findings"][0]["fact"]["key"], "early", "{all}");
    assert_eq!(all["findings"][1]["fact"]["key"], "late", "{all}");
    assert_eq!(all["findings"].as_array().unwrap().len(), 3, "{all}");
    let difference = &all["findings"][2];
    assert_eq!(difference["kind"], "values_differ");
    assert_eq!(difference["field"], "unknown");
    assert_eq!(difference["values"][0]["key"], "early");
    assert_eq!(difference["values"][0]["in_force"], false);
    assert_eq!(difference["values"][1]["key"], "late");
    assert_eq!(difference["values"][1]["in_force"], true);
    let recorded = store
        .call(
            site(),
            "operation.check",
            json!({"operation":operation, "as_of":day(4), "basis":"recorded"}),
        )
        .await;
    assert_eq!(recorded["records_applied"], 4, "{recorded}");
    let values = &recorded["findings"][2]["values"];
    assert_eq!(values[0]["key"], "late");
    assert_eq!(values[0]["in_force"], false);
    assert_eq!(values[1]["key"], "early");
    assert_eq!(values[1]["in_force"], true);
    assert_eq!(recorded["findings"][0]["fact"]["key"], "late", "{recorded}");
    assert_eq!(
        recorded["findings"][1]["fact"]["key"], "early",
        "{recorded}"
    );
    let before = store
        .call(
            site(),
            "operation.check",
            json!({"operation":operation, "as_of":"2020-01-01T00:00:00Z", "basis":"recorded"}),
        )
        .await;
    assert_eq!(before["records_applied"], 0, "{before}");
    assert_eq!(before["findings"], json!([]), "{before}");
    let outsider = RequestIdentity {
        namespace: "elsewhere".to_owned(),
        actor_id: Some("outsider".to_owned()),
        ..Default::default()
    };
    let refused = store
        .refused(
            outsider,
            "operation.check",
            json!({"operation":operation,"namespace":"elsewhere"}),
        )
        .await;
    assert!(refused.to_string().contains("not found"), "{refused}");
    assert!(!refused.to_string().contains("unknown"), "{refused}");
}

#[tokio::test]
async fn untyped_check_reads_an_absent_id_as_not_loaded_and_refuses_non_field_nodes() {
    let store = Store::new().await;
    store.call(site(), "forms.load", json!({"document": {
        "form_id":"only-form", "revision":"1", "title":"Only form",
        "source":{"url":"https://forms.example/only.pdf", "sha256":"b".repeat(64)},
        "document_type":{"id":"foo", "name":"Foo", "system":true},
        "fields":[{"name":"document_type:foo", "definition":"A field", "value_type":"text"}, {"name":"only-form", "definition":"Same name as a form", "value_type":"text"}],
        "items":[{"label":"Field", "page":1, "order":1, "item_kind":"text", "relation":"states", "field":"document_type:foo"}, {"label":"Same name", "page":1, "order":2, "item_kind":"text", "relation":"states", "field":"only-form"}]
    }})).await;
    store.call(site(), "forms.load", json!({"document": {
        "form_id":"...", "revision":"1", "title":"Punctuation form",
        "source":{"url":"https://forms.example/symbol.pdf", "sha256":"c".repeat(64)}, "items":[]
    }})).await;
    let field = store
        .call(
            site(),
            "forms.resolve",
            json!({"text":"only-form", "types":["field"], "min_rung":"exact"}),
        )
        .await;
    assert!(
        field["hits"]
            .as_array()
            .unwrap()
            .iter()
            .any(|hit| hit["name"] == "only-form"),
        "{field}"
    );
    // An id no forms node has is a field the forms pack does not hold, as an absent name is.
    let absent = "11111111-1111-4111-8111-111111111111";
    let opened = store.call(site(), "operation.open", json!({})).await;
    let operation = opened["operation_id"].as_str().unwrap();
    store
        .record(
            operation,
            json!([{"kind":"fact", "key":"fact", "field":absent, "value":1, "observed_at":day(1)}]),
        )
        .await;
    let checked = store
        .call(
            site(),
            "operation.check",
            json!({"operation":operation, "as_of":day(2)}),
        )
        .await;
    assert_eq!(
        checked["findings"].as_array().map(Vec::len),
        Some(1),
        "{checked}"
    );
    assert_eq!(
        checked["findings"][0]["kind"], "field_not_loaded",
        "{checked}"
    );
    assert_eq!(checked["findings"][0]["field"], absent, "{checked}");
    // A node the forms pack holds that is not a field stays an error.
    for (field, expected) in [
        ("only-form", "answered a node of type"),
        ("...", "answered a node of type"),
        ("document_type:foo", "answered a node of type"),
    ] {
        let opened = store.call(site(), "operation.open", json!({})).await;
        let operation = opened["operation_id"].as_str().unwrap();
        store.record(operation, json!([{"kind":"fact", "key":"fact", "field":field, "value":1, "observed_at":day(1)}])).await;
        let refused = store
            .refused(
                site(),
                "operation.check",
                json!({"operation":operation, "as_of":day(2)}),
            )
            .await;
        assert!(refused.to_string().contains(expected), "{refused}");
        assert!(refused.to_string().contains(field), "{refused}");
        assert!(
            !refused.to_string().contains("field_not_loaded"),
            "{refused}"
        );
    }
}

#[tokio::test]
async fn untyped_check_missing_punctuation_is_not_a_resolver_error() {
    let store = Store::new().await;
    let opened = store.call(site(), "operation.open", json!({})).await;
    let operation = opened["operation_id"].as_str().unwrap();
    store.record(operation, json!([{"kind":"fact", "key":"symbol", "field":" ... ", "value":1, "observed_at":day(1)}])).await;
    let checked = store
        .call(
            site(),
            "operation.check",
            json!({"operation":operation, "as_of":day(2)}),
        )
        .await;
    assert_eq!(
        checked["findings"][0]["kind"], "field_not_loaded",
        "{checked}"
    );
    assert_eq!(checked["findings"][0]["field"], " ... ", "{checked}");
}

#[tokio::test]
async fn untyped_check_propagates_forms_lookup_denial() {
    use khive_runtime::{AllowAllGate, Gate, GateDecision, GateError, GateRequest};
    use std::sync::Arc;
    #[derive(Debug)]
    struct DenyNeighbourhood;
    impl Gate for DenyNeighbourhood {
        fn check(&self, request: &GateRequest) -> Result<GateDecision, GateError> {
            if request.verb == "forms.neighbourhood" {
                return Ok(GateDecision::Deny {
                    reason: "neighbourhood deliberately denied".into(),
                });
            }
            AllowAllGate.check(request)
        }
    }
    let packs = vec![
        "kg".to_owned(),
        "forms".to_owned(),
        OperationPack::NAME.to_owned(),
    ];
    let runtime = KhiveRuntime::new(RuntimeConfig {
        db_path: None,
        packs: packs.clone(),
        actor_id: Some(SITE.into()),
        ..RuntimeConfig::no_embeddings()
    })
    .unwrap();
    let mut builder = VerbRegistryBuilder::new();
    builder.with_actor_id(Some(SITE.into()));
    builder.with_gate(Arc::new(DenyNeighbourhood));
    PackRegistry::register_packs(&packs, runtime.clone(), &mut builder).unwrap();
    let registry = builder.build().unwrap();
    registry
        .apply_schema_plans_with_map(&Default::default(), runtime.backend())
        .unwrap();
    runtime.install_edge_rules(registry.all_edge_rules());
    let store = Store {
        registry,
        _runtime: runtime,
    };
    let opened = store.call(site(), "operation.open", json!({})).await;
    let operation = opened["operation_id"].as_str().unwrap();
    store
        .record(
            operation,
            json!([{"kind":"fact", "key":"f", "field":"missing", "value":1, "observed_at":day(1)}]),
        )
        .await;
    let refused = store
        .refused(
            site(),
            "operation.check",
            json!({"operation":operation, "as_of":day(2)}),
        )
        .await;
    assert!(
        refused
            .to_string()
            .contains("neighbourhood deliberately denied"),
        "{refused}"
    );
    assert!(
        !refused.to_string().contains("field_not_loaded"),
        "{refused}"
    );
}

#[tokio::test]
async fn untyped_check_does_not_require_resolve_for_an_ordinary_field_read() {
    use khive_runtime::{AllowAllGate, Gate, GateDecision, GateError, GateRequest};
    use std::sync::Arc;
    #[derive(Debug)]
    struct DenyResolve;
    impl Gate for DenyResolve {
        fn check(&self, request: &GateRequest) -> Result<GateDecision, GateError> {
            if request.verb == "forms.resolve" {
                return Ok(GateDecision::Deny {
                    reason: "resolve deliberately denied".into(),
                });
            }
            AllowAllGate.check(request)
        }
    }
    let packs = vec![
        "kg".to_owned(),
        "forms".to_owned(),
        OperationPack::NAME.to_owned(),
    ];
    let runtime = KhiveRuntime::new(RuntimeConfig {
        db_path: None,
        packs: packs.clone(),
        actor_id: Some(SITE.into()),
        ..RuntimeConfig::no_embeddings()
    })
    .unwrap();
    let mut builder = VerbRegistryBuilder::new();
    builder.with_actor_id(Some(SITE.into()));
    builder.with_gate(Arc::new(DenyResolve));
    PackRegistry::register_packs(&packs, runtime.clone(), &mut builder).unwrap();
    let registry = builder.build().unwrap();
    registry
        .apply_schema_plans_with_map(&Default::default(), runtime.backend())
        .unwrap();
    runtime.install_edge_rules(registry.all_edge_rules());
    let store = Store {
        registry,
        _runtime: runtime,
    };
    let opened = store.call(site(), "operation.open", json!({})).await;
    let operation = opened["operation_id"].as_str().unwrap();
    store
        .record(
            operation,
            json!([{"kind":"fact", "key":"f", "field":"missing", "value":1, "observed_at":day(1)}]),
        )
        .await;
    let checked = store
        .call(
            site(),
            "operation.check",
            json!({"operation":operation, "as_of":day(2)}),
        )
        .await;
    assert_eq!(
        checked["findings"][0]["kind"], "field_not_loaded",
        "{checked}"
    );
}
