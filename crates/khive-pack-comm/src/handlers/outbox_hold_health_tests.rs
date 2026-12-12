use super::*;
use crate::{
    record_outbox_scan, record_outbox_scan_with_holds, CommPack, OutboxScan, OutboxScanOutcome,
};
use khive_runtime::curation::{OutboundHealthSummary, OutboundHoldCounts};
use khive_runtime::{
    present, Namespace, PresentationMode, RuntimeConfig, VerbRegistry, VerbRegistryBuilder,
};

const SLUG: &str = "held@example.com";
const FIELDS: [&str; 3] = [
    "held_external_id_unverifiable_rows",
    "held_delivery_unknown_rows",
    "unrecorded_delivery_unknown_results",
];

struct Fixture {
    runtime: KhiveRuntime,
    token: NamespaceToken,
    registry: VerbRegistry,
    _directory: tempfile::TempDir,
}

impl Fixture {
    fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let runtime = KhiveRuntime::new_for_test(RuntimeConfig {
            db_path: Some(directory.path().join("hold-health.db")),
            ..RuntimeConfig::no_embeddings()
        })
        .unwrap();
        let token = runtime.authorize(Namespace::local()).unwrap();
        let mut builder = VerbRegistryBuilder::new();
        builder.register(khive_pack_kg::KgPack::new(runtime.clone()));
        builder.register(CommPack::new(runtime.clone()));
        Self {
            runtime,
            token,
            registry: builder.build().unwrap(),
            _directory: directory,
        }
    }

    async fn record(&self, scan: OutboxScan, holds: Option<OutboundHoldCounts>) {
        record_outbox_scan_with_holds(&self.runtime, &self.token, "email", SLUG, scan, holds)
            .await
            .unwrap();
    }

    async fn health(&self) -> Value {
        self.registry
            .dispatch("comm.health", json!({}))
            .await
            .unwrap()
    }

    async fn stored(&self) -> Note {
        let id = super::super::quarantine_heartbeat::heartbeat_note_id("local", "email", SLUG);
        self.runtime
            .notes(&self.token)
            .unwrap()
            .get_note(id)
            .await
            .unwrap()
            .unwrap()
    }
}

fn at(seconds: i64) -> DateTime<Utc> {
    DateTime::from_timestamp(seconds, 0).unwrap()
}

fn success(seconds: i64) -> OutboxScan {
    OutboxScan {
        completed_at: at(seconds),
        interval_secs: 5,
        outcome: OutboxScanOutcome::Success {
            pending_rows_seen: 0,
            pending_rows_limit: 200,
            oldest_pending_created_at: None,
            backlog: OutboundHealthSummary {
                observed_at: at(seconds - 1),
                undelivered_rows: 0,
                backoff_rows: 0,
                oldest_undelivered_created_at: None,
                oldest_backoff_created_at: None,
                earliest_backoff_next_attempt_at: None,
                max_backoff_delivery_attempts: None,
            },
        },
    }
}

fn counts(external_id_unverifiable: u64, delivery_unknown: u64) -> Option<OutboundHoldCounts> {
    Some(OutboundHoldCounts {
        external_id_unverifiable,
        delivery_unknown,
        unrecorded_delivery_unknown: 0,
    })
}

fn assert_counts(health: &Value, external: u64, unknown: u64) {
    let outbox = &health["channels"][0]["outbox"];
    assert_eq!(outbox.get(FIELDS[0]), Some(&json!(external)));
    assert_eq!(outbox.get(FIELDS[1]), Some(&json!(unknown)));
}

fn assert_unknown(health: &Value) {
    let outbox = &health["channels"][0]["outbox"];
    for field in FIELDS {
        assert_eq!(outbox.get(field), Some(&Value::Null), "{field}: {health}");
    }
}

#[tokio::test]
async fn held_counts_from_real_backlog_snapshot_persist_and_reach_health() {
    let f = Fixture::new();
    for hold in [
        None,
        Some("external_id_unverifiable"),
        Some("delivery_unknown"),
        Some("delivery_unknown"),
    ] {
        let note = Note::new("local", "message", "outbound fixture").with_properties(json!({
            "direction":"outbound", "to_actor":"email:recipient@example.com",
            "channel_slug":SLUG, "delivery_hold":hold,
        }));
        f.runtime
            .backend()
            .notes_for_namespace("local")
            .unwrap()
            .upsert_note(note)
            .await
            .unwrap();
    }
    let snapshot = f
        .runtime
        .outbound_channel_health(&f.token, "email:", SLUG, false)
        .await
        .unwrap();
    let observed = snapshot.backlog.observed_at.to_rfc3339();
    assert_eq!(snapshot.backlog.undelivered_rows, 1);
    f.record(
        OutboxScan {
            completed_at: Utc::now(),
            interval_secs: 5,
            outcome: OutboxScanOutcome::Success {
                pending_rows_seen: 0,
                pending_rows_limit: 200,
                oldest_pending_created_at: None,
                backlog: snapshot.backlog,
            },
        },
        Some(snapshot.holds),
    )
    .await;
    let stored = f.stored().await;
    let properties = stored.properties.as_ref().unwrap();
    assert_eq!(properties["outbox"]["backlog_observed_at"], observed);
    assert_eq!(properties["outbox"][FIELDS[0]], 1);
    assert_eq!(properties["outbox"][FIELDS[1]], 2);
    assert_eq!(
        properties["outbox"][FIELDS[2]], 0,
        "the store holds no trace of an unrecorded result, so the snapshot reports zero"
    );
    let health = f.health().await;
    assert_counts(&health, 1, 2);
    assert_eq!(health["channels"][0]["outbox"]["undelivered_rows"], 1);
    assert_eq!(
        health["channels"][0]["outbox"]["backlog_observed_at"],
        observed
    );
    assert_counts(
        &present(health, PresentationMode::Agent, Utc::now().timestamp()),
        1,
        2,
    );
    assert_eq!(
        f.stored().await,
        stored,
        "health must not mutate the observation"
    );
}

#[tokio::test]
async fn failure_retains_hold_snapshot_and_later_success_keeps_failure_evidence() {
    let f = Fixture::new();
    f.record(
        success(100),
        Some(OutboundHoldCounts {
            external_id_unverifiable: 4,
            delivery_unknown: 7,
            unrecorded_delivery_unknown: 5,
        }),
    )
    .await;
    f.record(
        OutboxScan {
            completed_at: at(110),
            interval_secs: 5,
            outcome: OutboxScanOutcome::Failure {
                error_message: "scan unavailable".into(),
            },
        },
        counts(99, 99),
    )
    .await;
    let failed = f.health().await;
    assert_counts(&failed, 4, 7);
    let outbox = &failed["channels"][0]["outbox"];
    assert_eq!(outbox[FIELDS[2]], 5, "a failed scan keeps the last count");
    assert_eq!(outbox["backlog_observed_at"], at(99).to_rfc3339());
    assert_eq!(outbox["last_success_at"], at(100).to_rfc3339());
    assert_eq!(outbox["last_failure_at"], at(110).to_rfc3339());
    assert_eq!(outbox["consecutive_failures"], 1);
    let before = f.stored().await;
    super::super::quarantine_heartbeat::handle_heartbeat(
        &f.runtime,
        &f.token,
        json!({
            "channel_kind":"email", "channel_slug":SLUG, "outcome":"failure",
            "poll_interval_secs":5, "error_class":"auth", "error_message":"inbound failure",
            "at":at(115).to_rfc3339(),
        }),
    )
    .await
    .unwrap();
    assert_eq!(
        f.stored().await.properties.unwrap()["outbox"],
        before.properties.unwrap()["outbox"]
    );

    f.record(success(120), counts(0, 0)).await;
    let health = f.health().await;
    assert_counts(&health, 0, 0);
    let channel = &health["channels"][0];
    assert_eq!(
        channel["outbox"]["backlog_observed_at"],
        at(119).to_rfc3339()
    );
    assert_eq!(channel["outbox"]["consecutive_failures"], 0);
    assert_eq!(channel["outbox"]["last_failure_at"], at(110).to_rfc3339());
    assert_eq!(
        channel["outbox"]["last_error"]["message"],
        "scan unavailable"
    );
    assert_eq!(channel["consecutive_failures"], 1);
    assert_eq!(channel["last_error"]["message"], "inbound failure");
    assert_counts(&present(health, PresentationMode::Agent, 120), 0, 0);

    // The retained public helper reports a new backlog without measuring holds.
    record_outbox_scan(&f.runtime, &f.token, "email", SLUG, success(130))
        .await
        .unwrap();
    let health = f.health().await;
    assert_unknown(&health);
    assert_eq!(
        health["channels"][0]["outbox"]["backlog_observed_at"],
        at(129).to_rfc3339()
    );
    assert_unknown(&present(health, PresentationMode::Agent, 130));
}

#[tokio::test]
async fn historical_and_never_successful_scans_have_unknown_hold_counts() {
    let f = Fixture::new();
    f.record(
        OutboxScan {
            completed_at: at(100),
            interval_secs: 5,
            outcome: OutboxScanOutcome::Failure {
                error_message: "first scan failed".into(),
            },
        },
        None,
    )
    .await;
    let health = f.health().await;
    assert_unknown(&health);
    assert_unknown(&present(health, PresentationMode::Agent, 100));
    let mut historical = f.stored().await;
    historical.properties.as_mut().unwrap()["outbox"] = json!({
        "backlog_observed_at":at(90).to_rfc3339(), "undelivered_rows":0,
        "backoff_rows":0, "last_scan_succeeded":true,
    });
    f.runtime
        .backend()
        .notes_for_namespace("local")
        .unwrap()
        .upsert_note(historical)
        .await
        .unwrap();
    let health = f.health().await;
    assert_unknown(&health);
    assert_unknown(&present(health, PresentationMode::Agent, 100));

    let mut without_scan = f.stored().await;
    without_scan
        .properties
        .as_mut()
        .unwrap()
        .as_object_mut()
        .unwrap()
        .remove("outbox");
    f.runtime
        .backend()
        .notes_for_namespace("local")
        .unwrap()
        .upsert_note(without_scan)
        .await
        .unwrap();
    let health = present(f.health().await, PresentationMode::Agent, 100);
    assert_eq!(health["channels"][0].get("outbox"), Some(&Value::Null));
}

#[tokio::test]
async fn invalid_scan_does_not_publish_hold_counts_or_a_health_row() {
    let f = Fixture::new();
    let mut scan = success(100);
    let OutboxScanOutcome::Success {
        pending_rows_seen, ..
    } = &mut scan.outcome
    else {
        unreachable!()
    };
    *pending_rows_seen = 201;
    assert!(
        record_outbox_scan_with_holds(&f.runtime, &f.token, "email", SLUG, scan, counts(1, 2))
            .await
            .is_err()
    );
    assert!(f.health().await["channels"].as_array().unwrap().is_empty());
}
