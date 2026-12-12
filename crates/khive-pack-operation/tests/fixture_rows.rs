//! Acceptance rows for the operation graph fixtures.
use std::collections::{BTreeMap, BTreeSet};

use khive_pack_forms as _;
use khive_pack_kg as _;
use khive_pack_operation::OperationPack;
use khive_runtime::{
    runtime_error_value, DomainDisposition, KhiveRuntime, PackRegistry, RequestIdentity,
    RuntimeConfig, RuntimeError, VerbRegistry, VerbRegistryBuilder,
};
use khive_types::Pack;
use serde::Deserialize;
use serde_json::{json, Value};

#[path = "fixture_rows/records_roundtrip.rs"]
mod records_roundtrip;
#[path = "fixture_rows/type_only.rs"]
mod type_only;

const TYPES: &str = "fixture-types";
const WRITER: &str = "preparer-1";
const DOMAIN_ROWS: &[&str] = &[
    "6892-4.9-1",
    "6892-4.9-2",
    "6892-4.9-3",
    "6892-4.9-4",
    "6892-4.9-5",
    "6892-4.9-6",
    "6892-4.9-7",
    "6892-4.9-8",
    "6892-4.9-9",
    "6892-4.9-10",
    "6892-4.9-11",
    "6892-4.9-12",
    "6892-4.9-13",
    "6892-4.9-14",
    "6892-4.9-15",
];
const TABLE_ROWS: &[&str] = &[
    "6893-1", "6893-2", "6893-3", "6893-4", "6893-5", "6893-6", "6893-7", "6893-8", "6893-9",
    "6893-10", "6893-11", "6893-12", "6893-13", "6893-14", "6893-15", "6893-16",
];
const PERMIT_ROWS: &[&str] = &[
    "6894-1", "6894-2", "6894-3", "6894-4", "6894-5", "6894-6", "6894-7", "6894-8", "6894-9",
    "6894-10", "6894-11", "6894-12", "6894-13", "6894-14", "6894-15", "6894-16",
];

#[derive(Deserialize)]
struct Fixture {
    document: Value,
    cases: Vec<Case>,
    waiting: Vec<Waiting>,
}

#[derive(Deserialize)]
struct Case {
    row: String,
    roundtrip_from: Option<String>,
    type_only_from: Option<String>,
    #[serde(default)]
    setup: Vec<Setup>,
    given: Option<Given>,
    expected: Option<Value>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Setup {
    verb: String,
    args: Value,
    #[serde(default)]
    namespace: Option<String>,
    #[serde(default)]
    actor: Option<String>,
    #[serde(default)]
    save: Option<String>,
    #[serde(default)]
    checks: Vec<PathCheck>,
    #[serde(default)]
    forbid_strings: Vec<String>,
    expect: Expect,
}

#[derive(Deserialize)]
#[serde(untagged, deny_unknown_fields)]
enum Expect {
    Ok {
        ok: Value,
    },
    Refused {
        refused: String,
        message: Option<String>,
    },
}

#[derive(Deserialize)]
struct Given {
    bindings: Value,
    records: Vec<Value>,
    as_of: Option<String>,
    group_by: Option<String>,
}

#[derive(Deserialize)]
struct Waiting {
    row: String,
    item: Option<u8>,
    reason: String,
}

struct Store {
    registry: VerbRegistry,
    _runtime: KhiveRuntime,
}

impl Store {
    fn new() -> Self {
        let packs = vec!["kg".into(), "forms".into(), OperationPack::NAME.into()];
        let runtime = KhiveRuntime::new(RuntimeConfig {
            db_path: None,
            packs: packs.clone(),
            actor_id: Some(WRITER.into()),
            ..RuntimeConfig::no_embeddings()
        })
        .expect("in-memory runtime");
        let mut builder = VerbRegistryBuilder::new();
        builder.with_actor_id(Some(WRITER.into()));
        PackRegistry::register_packs(&packs, runtime.clone(), &mut builder)
            .expect("register packs");
        let registry = builder.build().expect("verb registry");
        registry
            .apply_schema_plans_with_map(&Default::default(), runtime.backend())
            .expect("install schema");
        runtime.install_edge_rules(registry.all_edge_rules());
        Self {
            registry,
            _runtime: runtime,
        }
    }

    async fn dispatch(
        &self,
        verb: &str,
        params: Value,
        publish: bool,
    ) -> Result<Value, RuntimeError> {
        let (namespace, actor) = if publish {
            (TYPES, "type-author")
        } else {
            ("local", WRITER)
        };
        self.dispatch_as(verb, params, namespace, actor).await
    }

    async fn dispatch_as(
        &self,
        verb: &str,
        mut params: Value,
        namespace: &str,
        actor: &str,
    ) -> Result<Value, RuntimeError> {
        let identity = if namespace == TYPES {
            params["namespace"] = json!(TYPES);
            RequestIdentity {
                namespace: TYPES.into(),
                actor_id: Some(actor.into()),
                ..Default::default()
            }
        } else {
            RequestIdentity {
                namespace: namespace.into(),
                actor_id: Some(actor.into()),
                visible_namespaces: vec![TYPES.into()],
                ..Default::default()
            }
        };
        self.registry
            .dispatch_with_identity(verb, params, Some(identity))
            .await
    }

    async fn call(&self, row: &str, verb: &str, params: Value, publish: bool) -> Value {
        self.dispatch(verb, params, publish)
            .await
            .unwrap_or_else(|error| panic!("{row}: {verb}: {error}"))
    }
}

fn check_rows(fixtures: &[Fixture], expected: &[&str], runnable: &[&str]) {
    let mut seen = BTreeSet::new();
    for fixture in fixtures {
        for entry in &fixture.waiting {
            assert!(
                !entry.reason.trim().is_empty(),
                "{}: waiting reason",
                entry.row
            );
            assert!(
                !runnable.contains(&entry.row.as_str()),
                "{}: implemented row moved to waiting",
                entry.row
            );
            if entry.item.is_none() {
                assert!(
                    entry.reason.starts_with("withdrawn: "),
                    "{}: missing build item or withdrawal",
                    entry.row
                );
            }
            println!("{}: {}", entry.row, entry.reason);
            if let Some(item) = entry.item {
                assert!(
                    (1..=13).contains(&item),
                    "{}: unknown build item {item}",
                    entry.row
                );
            }
        }
        for row in fixture
            .cases
            .iter()
            .map(|c| c.row.as_str())
            .chain(fixture.waiting.iter().map(|w| w.row.as_str()))
        {
            assert!(expected.contains(&row), "{row}: unknown source row");
            assert!(seen.insert(row), "{row}: duplicate source row");
        }
    }
    for row in expected {
        assert!(seen.contains(row), "{row}: missing source row");
    }
}

fn assert_fields(row: &str, path: &str, actual: &Value, expected: &Value) {
    match expected {
        Value::Object(fields) => {
            assert!(
                actual.is_object(),
                "{row}: {path} is not an object: {actual}"
            );
            for (name, want) in fields {
                let value = actual
                    .get(name)
                    .unwrap_or_else(|| panic!("{row}: {path}.{name} is missing"));
                assert_fields(row, &format!("{path}.{name}"), value, want);
            }
        }
        Value::Array(values) => {
            let items = actual
                .as_array()
                .unwrap_or_else(|| panic!("{row}: {path} is not an array"));
            assert_eq!(items.len(), values.len(), "{row}: {path} length");
            for (i, (item, want)) in items.iter().zip(values).enumerate() {
                assert_fields(row, &format!("{path}[{i}]"), item, want);
            }
        }
        value => assert_eq!(actual, value, "{row}: {path}"),
    }
}

fn bind_setup_values(args: &mut Value, previous: &Value, document: &Value, row: &str) {
    bind_setup_values_with_saved(args, previous, &BTreeMap::new(), document, row);
}

async fn setup_case(store: &Store, fixture: &Fixture, case: &Case) {
    let mut previous = Value::Null;
    let mut saved = BTreeMap::new();
    for step in &case.setup {
        let mut args = step.args.clone();
        bind_setup_values_with_saved(&mut args, &previous, &saved, &fixture.document, &case.row);
        let publish = step.verb == "operation.define" || step.verb.starts_with("forms.");
        let namespace = step
            .namespace
            .as_deref()
            .unwrap_or(if publish { TYPES } else { "local" });
        let actor = step.actor.as_deref().unwrap_or(if namespace == TYPES {
            "type-author"
        } else {
            WRITER
        });
        let reply = store.dispatch_as(&step.verb, args, namespace, actor).await;
        let row = &case.row;
        match (&step.expect, reply) {
            (Expect::Ok { ok: fields }, Ok(value)) => {
                let mut expected = fields.clone();
                bind_setup_values_with_saved(
                    &mut expected,
                    &previous,
                    &saved,
                    &fixture.document,
                    row,
                );
                assert_fields(row, &step.verb, &value, &expected);
                assert_path_checks(
                    row,
                    &step.verb,
                    &value,
                    &step.checks,
                    &previous,
                    &saved,
                    &fixture.document,
                );
                assert_no_forbidden_strings(row, &step.verb, &value, &step.forbid_strings);
                if let Some(name) = &step.save {
                    assert!(
                        saved.insert(name.clone(), value.clone()).is_none(),
                        "{row}: duplicate saved step {name}"
                    );
                }
                previous = value;
            }
            (
                Expect::Refused {
                    refused: code,
                    message,
                },
                Err(error),
            ) => {
                assert!(
                    step.checks.is_empty() && step.forbid_strings.is_empty() && step.save.is_none(),
                    "{row}: {} refusal step cannot use checks, forbid_strings or save",
                    step.verb
                );
                let projected = runtime_error_value(error, DomainDisposition::NotCommitted);
                assert!(
                    projected["kind"] == code.as_str() || projected["code"] == code.as_str(),
                    "{row}: {} expected {code}, got {projected}",
                    step.verb
                );
                if let Some(message) = message {
                    assert_eq!(
                        projected["message"].as_str(),
                        Some(message.as_str()),
                        "{row}: {} refusal message",
                        step.verb
                    );
                }
                previous = Value::Null;
            }
            (Expect::Ok { .. }, Err(error)) => panic!("{row}: {}: {error}", step.verb),
            (Expect::Refused { refused: code, .. }, Ok(_)) => {
                panic!("{row}: {} succeeded, expected {code}", step.verb)
            }
        }
    }
}

async fn exercise(store: &Store, fixture: &Fixture, case: &Case) {
    let row = &case.row;
    let Some(expected) = &case.expected else {
        let has_assertion = match case.setup.last() {
            Some(step) => match &step.expect {
                Expect::Refused { .. } => true,
                Expect::Ok {
                    ok: Value::Object(fields),
                } => {
                    !fields.is_empty() || !step.checks.is_empty() || !step.forbid_strings.is_empty()
                }
                Expect::Ok { .. } => true,
            },
            None => false,
        };
        assert!(has_assertion, "{row}: no observable assertion");
        return;
    };
    let given = case
        .given
        .as_ref()
        .unwrap_or_else(|| panic!("{row}: missing given"));
    let operation_type = fixture.document["operation_types"][0]["id"]
        .as_str()
        .expect("operation type id");
    let opened = store
        .call(
            row,
            "operation.open",
            json!({"type": operation_type, "bindings": given.bindings}),
            false,
        )
        .await;
    let operation = opened["operation_id"]
        .as_str()
        .unwrap_or_else(|| panic!("{row}: missing operation_id"));
    for record in &given.records {
        store
            .call(
                row,
                "operation.record",
                json!({"operation": operation, "items": [record]}),
                false,
            )
            .await;
    }
    let mut params = json!({"operation": operation});
    if let Some(as_of) = &given.as_of {
        params["as_of"] = json!(as_of);
    }
    if let Some(group_by) = &given.group_by {
        params["group_by"] = json!(group_by);
    }
    let actual = store.call(row, "operation.frontier", params, false).await;
    assert!(
        expected
            .as_object()
            .is_some_and(|fields| !fields.is_empty()),
        "{row}: missing expected frontier fields"
    );
    assert_fields(row, "frontier", &actual, expected);
}

async fn run_source(files: &[(&str, &str)], rows: &[&str], runnable: &[&str]) {
    let fixtures: Vec<Fixture> = files
        .iter()
        .map(|(name, data)| serde_json::from_str(data).unwrap_or_else(|e| panic!("{name}: {e}")))
        .collect();
    check_rows(&fixtures, rows, runnable);
    let store = Store::new();
    for ((name, _), fixture) in files.iter().zip(&fixtures) {
        if !fixture.cases.is_empty()
            && fixture.cases.iter().all(|case| {
                !case.setup.is_empty()
                    || case.roundtrip_from.is_some()
                    || case.type_only_from.is_some()
            })
        {
            continue;
        }
        store
            .call(
                name,
                "operation.define",
                json!({"document": fixture.document}),
                true,
            )
            .await;
    }
    for fixture in &fixtures {
        for case in &fixture.cases {
            if case.type_only_from.is_some() {
                type_only::exercise(fixture, case).await;
            } else if case.roundtrip_from.is_some() {
                records_roundtrip::exercise(fixture, case).await;
            } else if case.setup.is_empty() {
                exercise(&store, fixture, case).await;
            } else {
                let fresh = Store::new();
                setup_case(&fresh, fixture, case).await;
                if case.expected.is_some() {
                    fresh
                        .call(
                            &case.row,
                            "operation.define",
                            json!({"document": fixture.document}),
                            true,
                        )
                        .await;
                }
                exercise(&fresh, fixture, case).await;
            }
        }
    }
}

#[tokio::test]
async fn domain_rows() {
    run_source(
        &[
            (
                "account move",
                include_str!("fixtures/domain-account-move.json"),
            ),
            (
                "building permit",
                include_str!("fixtures/domain-building-permit.json"),
            ),
            (
                "study enrolment",
                include_str!("fixtures/domain-study-enrolment.json"),
            ),
        ],
        DOMAIN_ROWS,
        &[
            "6892-4.9-2",
            "6892-4.9-4",
            "6892-4.9-7",
            "6892-4.9-8",
            "6892-4.9-9",
            "6892-4.9-10",
            "6892-4.9-12",
            "6892-4.9-13",
            "6892-4.9-14",
            "6892-4.9-15",
        ],
    )
    .await;
}

#[tokio::test]
async fn joint_filing_rows() {
    run_source(
        &[("joint filing", include_str!("fixtures/table-6893.json"))],
        TABLE_ROWS,
        &[
            "6893-1", "6893-2", "6893-3", "6893-4", "6893-5", "6893-6", "6893-8", "6893-9",
            "6893-14", "6893-15", "6893-16",
        ],
    )
    .await;
}

#[tokio::test]
async fn permit_rows() {
    run_source(
        &[("permit", include_str!("fixtures/permit-6894.json"))],
        PERMIT_ROWS,
        &[
            "6894-1", "6894-2", "6894-3", "6894-4", "6894-5", "6894-6", "6894-7", "6894-8",
            "6894-9", "6894-15", "6894-16",
        ],
    )
    .await;
}

#[tokio::test]
#[should_panic(expected = "6894-6: operation.frontier.variant.name")]
async fn permit_variant_requires_the_deciding_fact_about_the_bound_municipality() {
    let mut fixture: Fixture =
        serde_json::from_str(include_str!("fixtures/permit-6894.json")).unwrap();
    let index = fixture
        .cases
        .iter()
        .position(|case| case.row == "6894-6")
        .unwrap();
    let record = fixture.cases[index]
        .setup
        .iter_mut()
        .find(|step| step.verb == "operation.record")
        .unwrap();
    record.args["items"][1]["identity"] = json!({"kind":"person","key":"officer-1"});
    fixture.cases[index].setup.last_mut().unwrap().expect = Expect::Ok {
        ok: json!({"variant":{"name":"town"}}),
    };
    setup_case(&Store::new(), &fixture, &fixture.cases[index]).await;
}

#[tokio::test]
#[should_panic(expected = "6894-9: forms.load refusal message")]
async fn permit_alias_clash_rejects_a_different_forms_refusal() {
    let mut fixture: Fixture =
        serde_json::from_str(include_str!("fixtures/permit-6894.json")).unwrap();
    let index = fixture
        .cases
        .iter()
        .position(|case| case.row == "6894-9")
        .unwrap();
    let step = fixture.cases[index].setup.last_mut().unwrap();
    step.args["document"]["fields"][0]["known_as"][0]["vocabulary"] = json!("vocabulary");
    setup_case(&Store::new(), &fixture, &fixture.cases[index]).await;
}

#[tokio::test]
#[should_panic(expected = "6892-4.9-12: operation.frontier.items length")]
async fn account_move_history_rejects_a_signature_before_the_requested_time() {
    let mut fixture: Fixture =
        serde_json::from_str(include_str!("fixtures/domain-account-move.json")).unwrap();
    let index = fixture
        .cases
        .iter()
        .position(|case| case.row == "6892-4.9-12")
        .unwrap();
    let records = fixture.cases[index]
        .setup
        .iter_mut()
        .find(|step| step.verb == "operation.record")
        .unwrap()
        .args["items"]
        .as_array_mut()
        .unwrap();
    records
        .iter_mut()
        .find(|record| record["key"] == "signed")
        .unwrap()["observed_at"] = json!("2030-01-01T10:00:00Z");
    setup_case(&Store::new(), &fixture, &fixture.cases[index]).await;
}

#[tokio::test]
#[should_panic(expected = "6893-3: operation.frontier.items[0].candidates is missing")]
async fn unknown_validity_rejects_a_different_supplier() {
    let mut fixture: Fixture =
        serde_json::from_str(include_str!("fixtures/table-6893.json")).unwrap();
    let index = fixture
        .cases
        .iter()
        .position(|case| case.row == "6893-3")
        .unwrap();
    fixture.cases[index].setup[0].args["document"]["operation_types"][0]["requirements"][0]
        ["resolved_by"] = json!("office");
    setup_case(&Store::new(), &fixture, &fixture.cases[index]).await;
}

#[tokio::test]
#[should_panic(expected = "6893-4: operation.frontier.items[0].cites[0]")]
async fn invalid_validity_rejects_a_different_observation_sequence() {
    let mut fixture: Fixture =
        serde_json::from_str(include_str!("fixtures/table-6893.json")).unwrap();
    let index = fixture
        .cases
        .iter()
        .position(|case| case.row == "6893-4")
        .unwrap();
    let records = fixture.cases[index]
        .setup
        .iter_mut()
        .find(|step| step.verb == "operation.record")
        .unwrap()
        .args["items"]
        .as_array_mut()
        .unwrap();
    let valid = records
        .iter()
        .position(|record| record["key"] == "valid-item")
        .unwrap();
    let invalid = records
        .iter()
        .position(|record| record["key"] == "invalid-item")
        .unwrap();
    records.swap(valid, invalid);
    setup_case(&Store::new(), &fixture, &fixture.cases[index]).await;
}

#[tokio::test]
#[should_panic(expected = "6893-6: operation.frontier.groups length")]
async fn joint_filing_via_rejects_supplier_grouping_for_the_carrier_read() {
    let mut fixture: Fixture =
        serde_json::from_str(include_str!("fixtures/table-6893.json")).unwrap();
    let index = fixture
        .cases
        .iter()
        .position(|case| case.row == "6893-6")
        .unwrap();
    fixture.cases[index]
        .setup
        .iter_mut()
        .find(|step| step.verb == "operation.frontier" && step.args["group_by"] == "via")
        .unwrap()
        .args["group_by"] = json!("supplier");
    setup_case(&Store::new(), &fixture, &fixture.cases[index]).await;
}

#[tokio::test]
#[should_panic(expected = "6893-5: operation.frontier.steps[1].units[1].basis is missing")]
async fn joint_filing_inference_rejects_an_outcome_after_the_requested_time() {
    let mut fixture: Fixture =
        serde_json::from_str(include_str!("fixtures/table-6893.json")).unwrap();
    let index = fixture
        .cases
        .iter()
        .position(|case| case.row == "6893-5")
        .unwrap();
    fixture.cases[index]
        .setup
        .iter_mut()
        .find(|step| step.verb == "operation.record")
        .unwrap()
        .args["items"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|record| record["key"] == "issue-1")
        .unwrap()["observed_at"] = json!("2030-01-02T10:00:00Z");
    fixture.cases[index].setup.last_mut().unwrap().expect = Expect::Ok {
        ok: json!({"steps":[{}, {"units":[{}, {"basis":"inferred"}]}, {}, {}]}),
    };
    setup_case(&Store::new(), &fixture, &fixture.cases[index]).await;
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PathCheck {
    path: String,
    #[serde(default)]
    equals: Option<Value>,
    #[serde(default)]
    not_equals: Option<Value>,
}

fn split_path_segments(path: &str) -> Vec<&str> {
    let mut segments = Vec::new();
    let mut start = 0;
    let mut depth = 0usize;
    for (idx, ch) in path.char_indices() {
        match ch {
            '[' => depth += 1,
            ']' => depth = depth.saturating_sub(1),
            '.' if depth == 0 => {
                segments.push(&path[start..idx]);
                start = idx + 1;
            }
            _ => {}
        }
    }
    segments.push(&path[start..]);
    segments
}

fn value_matches_selector(value: &Value, want: &str) -> bool {
    match value {
        Value::String(s) => s == want,
        Value::Number(n) => n.to_string() == want,
        Value::Bool(b) => b.to_string() == want,
        _ => false,
    }
}

fn resolve_path<'a>(root: &'a Value, path: &str, row: &str) -> &'a Value {
    let mut current = root;
    for segment in split_path_segments(path) {
        if let Some((field, rest)) = segment.split_once('[') {
            let selector = rest
                .strip_suffix(']')
                .unwrap_or_else(|| panic!("{row}: malformed selector in {path}"));
            if !field.is_empty() {
                current = current
                    .get(field)
                    .unwrap_or_else(|| panic!("{row}: unresolved {path} at {field}"));
            }
            let items = current
                .as_array()
                .unwrap_or_else(|| panic!("{row}: {path} at {field} is not an array"));
            if let Some((key, want)) = selector.split_once('=') {
                let mut matches = items.iter().filter(|item| {
                    item.get(key)
                        .is_some_and(|v| value_matches_selector(v, want))
                });
                let first = matches.next().unwrap_or_else(|| {
                    panic!("{row}: unresolved {path}: no item with {key}={want}")
                });
                assert!(
                    matches.next().is_none(),
                    "{row}: ambiguous {path}: multiple items with {key}={want}"
                );
                current = first;
            } else {
                let index: usize = selector
                    .parse()
                    .unwrap_or_else(|_| panic!("{row}: invalid index {selector} in {path}"));
                current = items
                    .get(index)
                    .unwrap_or_else(|| panic!("{row}: index {index} out of bounds in {path}"));
            }
        } else {
            current = current
                .get(segment)
                .unwrap_or_else(|| panic!("{row}: unresolved {path} at {segment}"));
        }
    }
    current
}

fn bind_setup_values_with_saved(
    args: &mut Value,
    previous: &Value,
    saved: &BTreeMap<String, Value>,
    document: &Value,
    row: &str,
) {
    match args {
        Value::String(s) if s == "$document" => *args = document.clone(),
        Value::String(s) if s.starts_with("$prev.") => {
            *args = resolve_path(previous, &s["$prev.".len()..], row).clone();
        }
        Value::String(s) if s.starts_with("$saved.") => {
            let rest = &s["$saved.".len()..];
            let (name, path) = rest
                .split_once('.')
                .unwrap_or_else(|| panic!("{row}: unresolved {s}"));
            let root = saved
                .get(name)
                .unwrap_or_else(|| panic!("{row}: unknown saved step {name} in {s}"));
            *args = resolve_path(root, path, row).clone();
        }
        Value::Object(object) => {
            for value in object.values_mut() {
                bind_setup_values_with_saved(value, previous, saved, document, row);
            }
        }
        Value::Array(array) => {
            for value in array {
                bind_setup_values_with_saved(value, previous, saved, document, row);
            }
        }
        _ => {}
    }
}

fn assert_path_checks(
    row: &str,
    verb: &str,
    actual: &Value,
    checks: &[PathCheck],
    previous: &Value,
    saved: &BTreeMap<String, Value>,
    document: &Value,
) {
    for check in checks {
        assert!(
            check.equals.is_some() || check.not_equals.is_some(),
            "{row}: {verb}: check for {} needs equals or not_equals",
            check.path
        );
        let value = resolve_path(actual, &check.path, row);
        if let Some(expected) = &check.equals {
            let mut want = expected.clone();
            bind_setup_values_with_saved(&mut want, previous, saved, document, row);
            assert_fields(row, &format!("{verb}.{}", check.path), value, &want);
        }
        if let Some(unexpected) = &check.not_equals {
            let mut unwanted = unexpected.clone();
            bind_setup_values_with_saved(&mut unwanted, previous, saved, document, row);
            assert_ne!(
                value, &unwanted,
                "{row}: {verb}.{} must differ from {unwanted}",
                check.path
            );
        }
    }
}

fn assert_no_forbidden_strings(row: &str, path: &str, actual: &Value, forbidden: &[String]) {
    if forbidden.is_empty() {
        return;
    }
    match actual {
        Value::String(text) => {
            for needle in forbidden {
                assert!(
                    !text.contains(needle.as_str()),
                    "{row}: {path} exposed forbidden string {needle:?}: {text:?}"
                );
            }
        }
        Value::Array(items) => {
            for (index, item) in items.iter().enumerate() {
                assert_no_forbidden_strings(row, &format!("{path}[{index}]"), item, forbidden);
            }
        }
        Value::Object(fields) => {
            for (name, value) in fields {
                for needle in forbidden {
                    assert!(
                        !name.contains(needle.as_str()),
                        "{row}: {path} exposed forbidden key {needle:?}: {name:?}"
                    );
                }
                assert_no_forbidden_strings(row, &format!("{path}.{name}"), value, forbidden);
            }
        }
        _ => {}
    }
}

#[test]
#[should_panic(expected = "must differ")]
fn path_checks_reject_an_unchanged_digest() {
    let mut saved = BTreeMap::new();
    saved.insert(
        "v1".into(),
        json!({"parts": [{"part": "requirement:R1", "digest": "same-digest"}]}),
    );
    let actual = json!({"parts": [{"part": "requirement:R1", "digest": "same-digest"}]});
    let checks = vec![PathCheck {
        path: "parts[part=requirement:R1].digest".into(),
        equals: None,
        not_equals: Some(json!("$saved.v1.parts[part=requirement:R1].digest")),
    }];
    assert_path_checks(
        "test-row",
        "operation.contract",
        &actual,
        &checks,
        &Value::Null,
        &saved,
        &Value::Null,
    );
}

#[test]
#[should_panic(expected = "exposed forbidden string")]
fn forbid_strings_rejects_an_exposed_identity_or_value() {
    let actual = json!({
        "elements": [{"fields_before": ["applicant-secret-1"]}]
    });
    assert_no_forbidden_strings(
        "test-row",
        "operation.trace",
        &actual,
        &["applicant-secret-1".into()],
    );
}

#[tokio::test]
#[should_panic(expected = "6893-8: operation.contract.approved")]
async fn revised_requirement_rejects_an_unchanged_requirement_part() {
    let mut fixture: Fixture =
        serde_json::from_str(include_str!("fixtures/table-6893.json")).unwrap();
    let index = fixture
        .cases
        .iter()
        .position(|case| case.row == "6893-8")
        .unwrap();
    let v2 = fixture.cases[index]
        .setup
        .iter_mut()
        .find(|step| {
            step.verb == "operation.define"
                && step.args["document"]["operation_types"][0]["version"] == 2
        })
        .unwrap();
    v2.args["document"]["operation_types"][0]["requirements"][0]["level"] = json!("hard");
    setup_case(&Store::new(), &fixture, &fixture.cases[index]).await;
}

#[tokio::test]
#[should_panic(expected = "6893-14: operation.trace.elements[0].act_type")]
async fn untyped_trace_rejects_a_different_act_type_in_its_signature() {
    let mut fixture: Fixture =
        serde_json::from_str(include_str!("fixtures/table-6893.json")).unwrap();
    let index = fixture
        .cases
        .iter()
        .position(|case| case.row == "6893-14")
        .unwrap();
    let trace_step = fixture.cases[index]
        .setup
        .iter_mut()
        .find(|step| step.verb == "operation.trace")
        .unwrap();
    let Expect::Ok { ok } = &mut trace_step.expect else {
        panic!("expected ok trace step");
    };
    ok["elements"][0]["act_type"] = json!("submit");
    setup_case(&Store::new(), &fixture, &fixture.cases[index]).await;
}

#[tokio::test]
#[should_panic(expected = "6893-15: operation.conform.departures[sequence=4].kind")]
async fn typing_bind_rejects_a_mismatched_departure_kind() {
    let mut fixture: Fixture =
        serde_json::from_str(include_str!("fixtures/table-6893.json")).unwrap();
    let index = fixture
        .cases
        .iter()
        .position(|case| case.row == "6893-15")
        .unwrap();
    let conform_step = fixture.cases[index]
        .setup
        .iter_mut()
        .find(|step| step.verb == "operation.conform")
        .unwrap();
    let check = conform_step
        .checks
        .iter_mut()
        .find(|check| check.path == "departures[sequence=4]")
        .unwrap();
    check.equals.as_mut().unwrap()["kind"] = json!("before_precondition");
    setup_case(&Store::new(), &fixture, &fixture.cases[index]).await;
}
