#[path = "../../khive-runtime/tests/support/receipt_credentials.rs"]
mod receipt_credentials;

use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use khive_pack_brain::BrainPack;
use khive_pack_kg::KgPack;
use khive_pack_memory::MemoryPack;
use khive_runtime::{
    Gate, GateDecision, GateError, GateRequest, KhiveRuntime, Namespace, RequestIdentity,
    RuntimeConfig, VerbRegistry, VerbRegistryBuilder,
};
use khive_storage::types::{SqlStatement, SqlValue};
use serde_json::{json, Value};
use tokio::sync::Notify;

const ACTOR: &str = "lambda:observed-recall";
const OTHER_ACTOR: &str = "lambda:observed-peer";
const STARTUP_ACTOR: &str = "lambda:observed-host";
const OTHER_NAMESPACE: &str = "observed-other";
const QUERY: &str = "censused harbor beacon retrieval";
const TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Default, Debug)]
struct ObservingGate {
    observed: Mutex<Vec<GateRequest>>,
    denied_verb: Mutex<Option<&'static str>>,
    pause: Mutex<Option<Arc<AppendPause>>>,
}

impl Gate for ObservingGate {
    fn check(&self, request: &GateRequest) -> Result<GateDecision, GateError> {
        if request.verb == "memory.recall" || request.verb == "brain.record_serve" {
            self.observed.lock().unwrap().push(request.clone());
        }
        if request.verb == "brain.record_serve" {
            let pause = self.pause.lock().unwrap().clone();
            if let Some(pause) = pause {
                pause.entered.notify_one();
                let released = pause.released.lock().unwrap();
                let (_released, timer) = pause
                    .ready
                    .wait_timeout_while(released, TIMEOUT * 2, |released| !*released)
                    .unwrap();
                assert!(!timer.timed_out(), "scratch append was never released");
            }
        }
        let deny = self.denied_verb.lock().unwrap().as_ref() == Some(&request.verb.as_str());
        Ok(if deny {
            GateDecision::deny("scratch ledger fixture refusal")
        } else {
            GateDecision::allow()
        })
    }
}

#[derive(Default, Debug)]
struct AppendPause {
    entered: Notify,
    released: Mutex<bool>,
    ready: Condvar,
}

impl AppendPause {
    fn release(&self) {
        *self.released.lock().unwrap() = true;
        self.ready.notify_one();
    }
}

fn fixture() -> (KhiveRuntime, VerbRegistry, Arc<ObservingGate>) {
    let gate = Arc::new(ObservingGate::default());
    let mut config = RuntimeConfig {
        db_path: None,
        actor_id: Some(STARTUP_ACTOR.into()),
        brain_profile: None,
        visible_namespaces: vec![
            Namespace::parse(OTHER_ACTOR).unwrap(),
            Namespace::parse(OTHER_NAMESPACE).unwrap(),
        ],
        ..RuntimeConfig::no_embeddings()
    };
    config.brain.fleet_readers = vec![ACTOR.into()];
    let runtime = receipt_credentials::with_receipt_credentials(KhiveRuntime::new(config).unwrap());
    let mut builder = VerbRegistryBuilder::new();
    builder
        .with_actor_id(Some(STARTUP_ACTOR.into()))
        .with_visible_namespaces(runtime.config().visible_namespaces.clone())
        .with_gate(gate.clone());
    builder.register(KgPack::new(runtime.clone()));
    builder.register(BrainPack::new(runtime.clone()));
    builder.register(MemoryPack::new(runtime.clone()));
    (runtime, builder.build().unwrap(), gate)
}

fn identity(actor: Option<&str>, namespace: &str) -> RequestIdentity {
    RequestIdentity {
        namespace: namespace.into(),
        actor_id: actor.map(str::to_owned),
        visible_namespaces: vec![OTHER_ACTOR.into(), OTHER_NAMESPACE.into()],
        ..Default::default()
    }
}

async fn call(registry: &VerbRegistry, verb: &str, args: Value) -> Value {
    registry
        .dispatch_with_identity(verb, args, Some(identity(Some(ACTOR), "local")))
        .await
        .unwrap_or_else(|error| panic!("{verb}: {error}"))
}

async fn ledger_rows(runtime: &KhiveRuntime, query: &str) -> Vec<Value> {
    let mut reader = runtime.sql().reader().await.unwrap();
    reader
        .query_all(SqlStatement::new(
            "SELECT target_id, rank, served_to_actor, serve_attribution, accounting_profile_id
             FROM brain_serve_ledger WHERE query_raw = ?1 ORDER BY rank",
            vec![SqlValue::Text(query.into())],
        ))
        .await
        .unwrap()
        .iter()
        .map(|row| {
            json!({
                "target_id": row.text("target_id").unwrap(),
                "rank": row.i64_or_none("rank"),
                "actor": row.text_or_none("served_to_actor"),
                "attribution": row.text_or_none("serve_attribution"),
                "profile": row.text_or_none("accounting_profile_id"),
            })
        })
        .collect()
}

async fn stored_returns(runtime: &KhiveRuntime, query: &str, expected: usize) -> Vec<Value> {
    tokio::time::timeout(TIMEOUT, async {
        loop {
            let rows = ledger_rows(runtime, query).await;
            if rows.len() >= expected {
                return rows;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the scratch ledger reaches the expected committed row count")
}

async fn drain_recalls() {
    tokio::time::timeout(TIMEOUT, async {
        while khive_runtime::recall_ledger_snapshot().pending != 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("scratch recall tasks drained");
}

#[tokio::test]
#[serial_test::serial(serve_ledger)]
async fn real_recall_records_final_rank_and_resolved_dispatch_actor() {
    let (runtime, registry, gate) = fixture();
    for (label, salience) in [("first", 0.9), ("second", 0.8), ("third", 0.7)] {
        call(
            &registry,
            "memory.remember",
            json!({
                "content": format!("{QUERY} {label}"),
                "salience": salience,
                "decay_factor": 0.0,
            }),
        )
        .await;
    }

    let results = call(
        &registry,
        "memory.recall",
        json!({"query": QUERY, "top_k": 2}),
    )
    .await;
    let returned = results.as_array().expect("normal recall results");
    assert_eq!(returned.len(), 2);

    let stored = stored_returns(&runtime, QUERY, returned.len()).await;
    assert_eq!(
        stored.len(),
        returned.len(),
        "record exactly the two returned targets"
    );
    let stored_actor = {
        let requests = gate.observed.lock().unwrap();
        let recall = requests
            .iter()
            .find(|request| request.verb == "memory.recall")
            .expect("real recall gate request");
        let append = requests
            .iter()
            .find(|request| request.verb == "brain.record_serve")
            .expect("real background append gate request");
        assert_eq!(recall.actor.id, ACTOR);
        assert_eq!(append.actor, recall.actor);
        assert_eq!(append.namespace, recall.namespace);
        format!("{}:{}", recall.actor.kind, recall.actor.id)
    };
    for (rank, (row, hit)) in stored.iter().zip(returned).enumerate() {
        assert_eq!(row["target_id"], hit["full_id"]);
        assert_eq!(row["rank"], rank);
        assert_eq!(row["actor"], stored_actor);
        assert_eq!(row["attribution"], "configured_defaults");
        assert_eq!(hit["serve_attribution"], "unspecified");
        assert_eq!(row["profile"], Value::Null);
    }
    drain_recalls().await;
}

#[tokio::test]
async fn ordered_batch_keeps_original_positions_and_ignores_actor_payloads() {
    let (runtime, registry, gate) = fixture();
    let writer = identity(Some(OTHER_ACTOR), "local");
    let unordered = json!({
        "consumer_kind": "recall",
        "query_raw": "repeated row fixture",
        "target_ids": ["existing"],
        "served_at": 100_000_000,
    });
    let provisioned = registry
        .dispatch_with_identity("brain.record_serve", unordered, Some(writer))
        .await
        .unwrap();
    assert_eq!(provisioned["written"], 1);

    let mut ordered = json!({
        "consumer_kind": "recall",
        "query_raw": "repeated row fixture",
        "target_ids": ["first", "existing", "third"],
        "served_at": 100_000_000,
        "ordered_targets": true,
    });
    ordered["served_to_actor"] = json!("actor:lambda:caller-supplied");
    assert!(
        registry
            .dispatch_with_identity(
                "brain.record_serve",
                ordered.clone(),
                Some(identity(Some(ACTOR), "local"))
            )
            .await
            .is_err(),
        "the ledger cannot derive a principal from invocation parameters"
    );
    ordered.as_object_mut().unwrap().remove("served_to_actor");
    let appended = call(&registry, "brain.record_serve", ordered).await;
    assert_eq!(appended["written"], 2);
    assert_eq!(appended["skipped"], 1);

    let rows = stored_returns(&runtime, "repeated row fixture", 3).await;
    let observed = gate.observed.lock().unwrap();
    let actor_label = |id| {
        let request = observed
            .iter()
            .find(|request| request.actor.id == id)
            .expect("actual gate principal");
        format!("{}:{}", request.actor.kind, request.actor.id)
    };
    assert_eq!(
        rows,
        [
            json!({"target_id": "existing", "rank": null, "actor": actor_label(OTHER_ACTOR), "attribution": "unspecified", "profile": null}),
            json!({"target_id": "first", "rank": 0, "actor": actor_label(ACTOR), "attribution": "unspecified", "profile": null}),
            json!({"target_id": "third", "rank": 2, "actor": actor_label(ACTOR), "attribution": "unspecified", "profile": null}),
        ],
    );
}

#[tokio::test]
#[serial_test::serial(serve_ledger)]
async fn recall_ledger_distinguishes_failed_resolution_from_unreadable_selected_profile() {
    for (denial, bound, expected) in [
        ("brain.resolve", false, "unspecified"),
        ("brain.profile", true, "unattributed"),
        ("", true, "profile"),
    ] {
        let (runtime, registry, gate) = fixture();
        if bound {
            call(
                &registry,
                "brain.create_profile",
                json!({"name":"observed-profile", "consumer_kind":"recall"}),
            )
            .await;
            call(
                &registry,
                "brain.bind",
                json!({"profile_id":"observed-profile", "actor":ACTOR, "consumer_kind":"recall"}),
            )
            .await;
        }
        if !denial.is_empty() {
            *gate.denied_verb.lock().unwrap() = Some(denial);
        }
        call(
            &registry,
            "memory.remember",
            json!({"content":QUERY, "salience":0.9}),
        )
        .await;
        let result = call(
            &registry,
            "memory.recall",
            json!({"query":QUERY, "top_k":1}),
        )
        .await;
        assert_eq!(result.as_array().unwrap().len(), 1);
        let rows = stored_returns(&runtime, QUERY, 1).await;
        assert_eq!(rows[0]["attribution"], expected);
        assert_eq!(
            rows[0]["profile"],
            if expected == "profile" {
                json!("observed-profile")
            } else {
                Value::Null
            }
        );
        drain_recalls().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial(serve_ledger)]
async fn asynchronous_ledger_observes_only_commits_after_delay_failure_and_replay() {
    const FAILED_QUERY: &str = "failed synthetic anchor query";
    let (runtime, registry, gate) = fixture();
    for text in [QUERY, FAILED_QUERY] {
        call(
            &registry,
            "memory.remember",
            json!({"content": text, "salience": 0.9}),
        )
        .await;
    }

    let paused = Arc::new(AppendPause::default());
    *gate.pause.lock().unwrap() = Some(paused.clone());
    let hits = call(
        &registry,
        "memory.recall",
        json!({"query": QUERY, "top_k":1}),
    )
    .await;
    assert_eq!(hits.as_array().unwrap().len(), 1);
    tokio::time::timeout(TIMEOUT, paused.entered.notified())
        .await
        .expect("background task reaches its own gate");
    let before = ledger_rows(&runtime, QUERY).await;
    let coverage = || {
        json!({
            "since": "2020-01-01T00:00:00Z",
            "until": "2099-01-01T00:00:00Z",
            "include_serve_ledger": true,
        })
    };
    let while_paused = call(&registry, "brain.event_counts", coverage()).await;
    paused.release();
    *gate.pause.lock().unwrap() = None;
    assert!(before.is_empty(), "the returned hit preceded ledger commit");
    assert_eq!(
        while_paused["serve_ledger"]["coverage"]["committed_rows"],
        0
    );
    assert_eq!(
        while_paused["serve_ledger"]["coverage"]["returned_hit_coverage"],
        "unknown"
    );
    drain_recalls().await;

    let persisted = ledger_rows(&runtime, QUERY).await;
    assert_eq!(persisted.len(), 1);
    let append_args = {
        let requests = gate.observed.lock().unwrap();
        requests
            .iter()
            .find(|request| request.verb == "brain.record_serve")
            .unwrap()
            .args
            .clone()
    };
    let repeated = call(&registry, "brain.record_serve", append_args).await;
    assert_eq!(repeated["written"], 0);
    assert_eq!(repeated["skipped"], 1);
    assert_eq!(ledger_rows(&runtime, QUERY).await, persisted);

    {
        let mut writer = runtime.sql().writer().await.unwrap();
        writer
            .execute_script(
                "CREATE TRIGGER observed_recall_refusal BEFORE INSERT ON brain_serve_ledger
                 WHEN NEW.query_raw = 'failed synthetic anchor query'
                 BEGIN SELECT RAISE(ABORT, 'scratch ledger write failure'); END"
                    .into(),
            )
            .await
            .unwrap();
    }
    let returned_after_failure = call(
        &registry,
        "memory.recall",
        json!({"query": FAILED_QUERY, "top_k": 1}),
    )
    .await;
    assert_eq!(returned_after_failure.as_array().unwrap().len(), 1);
    drain_recalls().await;
    assert!(ledger_rows(&runtime, FAILED_QUERY).await.is_empty());

    let observed = call(&registry, "brain.event_counts", coverage()).await;
    let offered = hits.as_array().unwrap().len() + returned_after_failure.as_array().unwrap().len();
    assert_eq!(
        offered, 2,
        "the controlled fixture knows the offered denominator"
    );
    assert_eq!(observed["serve_ledger"]["coverage"]["committed_rows"], 1);
    assert_eq!(
        observed["serve_ledger"]["coverage"]["returned_hit_count"],
        Value::Null
    );
    assert_eq!(
        observed["serve_ledger"]["coverage"]["returned_hit_coverage"],
        "unknown"
    );
}

#[tokio::test]
#[serial_test::serial(serve_ledger)]
async fn invalid_explicit_profile_returns_no_served_row() {
    let (runtime, registry, gate) = fixture();
    call(
        &registry,
        "memory.remember",
        json!({"content": QUERY, "salience": 0.9}),
    )
    .await;
    let refusal = registry
        .dispatch_with_identity(
            "memory.recall",
            json!({"query": QUERY, "profile_id": "missing-observed-profile"}),
            Some(identity(Some(ACTOR), "local")),
        )
        .await
        .unwrap_err();
    assert!(refusal.to_string().contains("missing-observed-profile"));
    drain_recalls().await;
    assert!(ledger_rows(&runtime, QUERY).await.is_empty());
    assert!(gate
        .observed
        .lock()
        .unwrap()
        .iter()
        .all(|request| request.verb != "brain.record_serve"));
}

fn count_window() -> Value {
    json!({
        "since": "1969-12-31T23:59:59.999999Z",
        "until": "1970-01-01T00:00:00.000003Z",
        "include_serve_ledger": true,
    })
}

async fn record_for(
    registry: &VerbRegistry,
    actor: Option<&str>,
    namespace: &str,
    at: i64,
    targets: &[&str],
    profile: Option<&str>,
    marker: &str,
) {
    let receipt = registry
        .dispatch_with_identity(
            "brain.record_serve",
            json!({
                "consumer_kind": "recall",
                "namespace": namespace,
                "query_raw": "daily ledger fixture",
                "target_ids": targets,
                "served_at": at,
                "served_by_profile_id": profile,
                "serve_attribution": marker,
            }),
            Some(identity(actor, namespace)),
        )
        .await
        .unwrap();
    assert_eq!(receipt["written"], targets.len());
}

async fn insert_legacy_count_row(runtime: &KhiveRuntime) {
    let mut writer = runtime.sql().writer().await.unwrap();
    writer
        .execute(SqlStatement::new(
            "INSERT INTO brain_serve_ledger
             (id, namespace, consumer_kind, resolved_profile_id, target_id, query_class, query_raw, served_at)
             VALUES ('legacy', 'local', 'recall', 'fallback', 'legacy', 'legacy', 'legacy', 0)",
            vec![],
        ))
        .await
        .unwrap();
}

#[tokio::test]
async fn daily_serve_ledger_uses_half_open_utc_and_authorized_actor_and_namespace() {
    let (runtime, registry, _) = fixture();
    for (actor, ns, at, targets, profile, marker) in [
        (
            Some(ACTOR),
            "local",
            -2,
            &["too-early"][..],
            Some("early"),
            "profile",
        ),
        (
            Some(ACTOR),
            "local",
            -1,
            &["one", "two"],
            Some("served"),
            "profile",
        ),
        (
            Some(ACTOR),
            "local",
            0,
            &["defaults"],
            None,
            "configured_defaults",
        ),
        (
            Some(OTHER_ACTOR),
            "local",
            1,
            &["peer"],
            None,
            "unattributed",
        ),
        (None, "local", 2, &["anonymous"], None, "unspecified"),
        (
            Some(ACTOR),
            "local",
            3,
            &["exclusive"],
            Some("late"),
            "profile",
        ),
        (
            Some(ACTOR),
            OTHER_NAMESPACE,
            0,
            &["other-ns"],
            Some("other-profile"),
            "profile",
        ),
    ] {
        record_for(&registry, actor, ns, at, targets, profile, marker).await;
    }
    insert_legacy_count_row(&runtime).await;
    call(
        &registry,
        "brain.record_serve",
        json!({
            "consumer_kind": "knowledge_compose",
            "query_raw": "non-recall cohort",
            "target_ids": ["outside-consumer-kind"],
            "served_at": 0,
            "served_by_profile_id": "outside-recall-profile",
        }),
    )
    .await;

    let before = call(&registry, "brain.event_counts", count_window()).await;
    let section = &before["serve_ledger"];
    assert_eq!(section["unit"], "committed_recall_target_row");
    assert_eq!(section["window"]["since"], "1969-12-31T23:59:59.999999Z");
    assert_eq!(section["window"]["until"], "1970-01-01T00:00:00.000003Z");
    assert_eq!(section["namespace"], "local");
    assert_eq!(
        section["groups"],
        json!([
            {"date":"1969-12-31","served_to_actor":format!("actor:{ACTOR}"),"accounting_profile_id":"served","serve_attribution":"profile","count":2},
            {"date":"1970-01-01","served_to_actor":format!("actor:{ACTOR}"),"accounting_profile_id":null,"serve_attribution":"configured_defaults","count":1},
        ]),
    );
    assert_eq!(
        section["coverage"],
        json!({
            "committed_rows": 3,
            "missing_actor_rows": 0,
            "missing_attribution_rows": 0,
            "no_accounting_profile_rows": 1,
            "returned_hit_coverage": "unknown",
            "returned_hit_count": null,
        }),
    );

    let mut fleet = count_window();
    fleet["all_actors"] = json!(true);
    let fleet_result = call(&registry, "brain.event_counts", fleet.clone()).await;
    let observed = &fleet_result["serve_ledger"];
    assert_eq!(observed["coverage"]["committed_rows"], 6);
    assert_eq!(observed["coverage"]["missing_actor_rows"], 2);
    assert_eq!(observed["coverage"]["missing_attribution_rows"], 1);
    assert_eq!(observed["coverage"]["no_accounting_profile_rows"], 3);
    let groups = observed["groups"].as_array().unwrap();
    assert!(groups.iter().any(|group| {
        group["accounting_profile_id"] == "fallback"
            && group["serve_attribution"] == Value::Null
            && group["unknown_dimensions"] == json!(["served_to_actor", "serve_attribution"])
    }));
    assert!(groups.iter().any(|group| {
        group["served_to_actor"] == Value::Null
            && group["serve_attribution"] == "unspecified"
            && group["unknown_dimensions"] == json!(["served_to_actor"])
    }));
    assert_eq!(
        groups
            .iter()
            .map(|group| group["count"].as_i64().unwrap())
            .sum::<i64>(),
        6
    );
    assert!(!observed.to_string().contains("other-profile"));

    fleet["namespace"] = json!(OTHER_NAMESPACE);
    let isolated = call(&registry, "brain.event_counts", fleet).await;
    assert_eq!(isolated["serve_ledger"]["namespace"], OTHER_NAMESPACE);
    assert_eq!(isolated["serve_ledger"]["coverage"]["committed_rows"], 1);
    assert_eq!(
        isolated["serve_ledger"]["groups"][0]["accounting_profile_id"],
        "other-profile"
    );

    let mut peer = count_window();
    peer["actor"] = json!(OTHER_ACTOR);
    let peer = call(&registry, "brain.event_counts", peer).await;
    assert_eq!(peer["serve_ledger"]["coverage"]["committed_rows"], 1);
    assert_eq!(
        peer["serve_ledger"]["groups"][0]["served_to_actor"],
        format!("actor:{OTHER_ACTOR}")
    );
    assert_eq!(peer["serve_ledger"]["coverage"]["missing_actor_rows"], 0);
}

#[tokio::test]
async fn omitted_until_uses_one_instant_for_events_and_committed_serve_rows() {
    let (_, registry, _) = fixture();
    let result = call(
        &registry,
        "brain.event_counts",
        json!({"since": "1970-01-01T00:00:00Z", "include_serve_ledger": true}),
    )
    .await;

    let event_until = result["until"].as_str().expect("event window upper bound");
    assert_eq!(
        result["serve_ledger"]["window"]["until"].as_str(),
        Some(event_until),
        "omitting until must give both windows the same upper bound"
    );
}

#[tokio::test]
async fn serve_ledger_opt_in_filters_preserve_the_ordinary_event_counts_contract() {
    let (_, registry, _) = fixture();
    let mut omitted = count_window();
    omitted
        .as_object_mut()
        .unwrap()
        .remove("include_serve_ledger");
    let ordinary = call(&registry, "brain.event_counts", omitted.clone()).await;
    assert!(ordinary.get("serve_ledger").is_none());
    for switch in [Value::Null, json!(false)] {
        let mut disabled = omitted.clone();
        disabled["include_serve_ledger"] = switch;
        let answer = call(&registry, "brain.event_counts", disabled).await;
        assert_eq!(
            serde_json::to_vec(&answer).unwrap(),
            serde_json::to_vec(&ordinary).unwrap()
        );
    }

    let mut mixed = count_window();
    mixed["kind"] = json!("recall_executed");
    mixed["exhaustive"] = json!(true);
    mixed["group_by"] = json!(["verb", "actor"]);
    let mixed_result = call(&registry, "brain.event_counts", mixed).await;
    assert_eq!(mixed_result["exhaustive"], true);
    assert_eq!(mixed_result["counts_by_verb_and_actor"], json!({}));
    assert_eq!(mixed_result["serve_ledger"]["groups"], json!([]));
    assert_eq!(
        mixed_result["serve_ledger"]["coverage"]["committed_rows"],
        0
    );
    assert_eq!(
        mixed_result["serve_ledger"]["coverage"]["returned_hit_coverage"],
        "unknown"
    );
    assert_eq!(
        mixed_result["serve_ledger"]["coverage"]["returned_hit_count"],
        Value::Null
    );

    for (extra, expected) in [
        (json!({"kind":"audit"}), "include_serve_ledger"),
        (json!({"verb":"memory.recall"}), "verb"),
        (json!({"actor":"lambda:invisible"}), "not visible"),
        (
            json!({"all_actors":true,"actor":OTHER_ACTOR}),
            "cannot be combined",
        ),
    ] {
        let mut request = count_window();
        request
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        let error = registry
            .dispatch_with_identity(
                "brain.event_counts",
                request,
                Some(identity(Some(ACTOR), "local")),
            )
            .await
            .unwrap_err();
        assert!(error.to_string().contains(expected), "{error}");
    }

    let mut fleet = count_window();
    fleet["all_actors"] = json!(true);
    let error = registry
        .dispatch_with_identity(
            "brain.event_counts",
            fleet,
            Some(identity(Some(OTHER_ACTOR), "local")),
        )
        .await
        .unwrap_err();
    assert!(
        error.to_string().contains("not a configured fleet reader"),
        "{error}"
    );
}

#[tokio::test]
async fn serve_ledger_refuses_over_budget_instead_of_reporting_a_partial_group() {
    let (runtime, registry, _) = fixture();
    {
        let mut writer = runtime.sql().writer().await.unwrap();
        writer
            .execute_script(
                "WITH RECURSIVE seq(n) AS (
                    SELECT 1 UNION ALL SELECT n + 1 FROM seq WHERE n < 50001
                 )
                 INSERT INTO brain_serve_ledger
                 (id, namespace, consumer_kind, target_id, query_class, query_raw, served_at, served_to_actor)
                 SELECT CAST(n AS TEXT), 'local', 'recall', CAST(n AS TEXT), 'fixture', 'fixture', 1,
                        'actor:lambda:observed-recall'
                 FROM seq"
                    .into(),
            )
            .await
            .unwrap();
    }
    let error = registry
        .dispatch_with_identity(
            "brain.event_counts",
            count_window(),
            Some(identity(Some(ACTOR), "local")),
        )
        .await
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("serve ledger window exceeds 50000 committed rows"),
        "{error}"
    );
    let mut ordinary = count_window();
    ordinary
        .as_object_mut()
        .unwrap()
        .remove("include_serve_ledger");
    assert!(call(&registry, "brain.event_counts", ordinary)
        .await
        .get("serve_ledger")
        .is_none());
}
