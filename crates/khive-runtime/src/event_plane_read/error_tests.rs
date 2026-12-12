use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use crate::{KhiveRuntime, Namespace, RuntimeConfig};
use khive_storage::event::{EventGroupBy, EventStore};
use khive_storage::{BatchWriteSummary, Event, EventFilter, Page, PageRequest, StorageResult};
use khive_types::{EventKind, EventOutcome, SubstrateKind};
use serde_json::{json, Value};
use uuid::Uuid;

use super::counts::{fetch_event_counts_window, fold_event_counts_window_exhaustive};
use super::grouping::{EventCountGroupBy, EventCountsAccumulator};

const CALLER: &str = "lambda:reader";
const SINCE: i64 = 1_000_000;

fn fixture() -> KhiveRuntime {
    let mut config = RuntimeConfig {
        db_path: None,
        brain_profile: None,
        actor_id: Some(CALLER.into()),
        visible_namespaces: vec![Namespace::parse("lambda:visible").unwrap()],
        ..RuntimeConfig::no_embeddings()
    };
    config.brain.fleet_readers = vec![CALLER.into()];
    KhiveRuntime::new(config).unwrap()
}

fn audit(outcome: EventOutcome, payload: Value, at: i64) -> Event {
    let mut event = Event::new(
        "local",
        "test.audit",
        EventKind::Audit,
        SubstrateKind::Note,
        CALLER,
    )
    .with_outcome(outcome)
    .with_payload(payload);
    event.created_at = at;
    event
}

async fn seed(runtime: &KhiveRuntime, event: Event) -> Uuid {
    let id = event.id;
    // Preserve fixture actor and historical payload rather than restamping it.
    runtime
        .backend()
        .events_for_namespace(&event.namespace)
        .unwrap()
        .append_event(event)
        .await
        .unwrap();
    id
}

#[tokio::test]
async fn verb_error_class_groups_failed_audit_rows_in_the_authorized_window() {
    let runtime = fixture();
    let token = runtime
        .authorize_with_visibility(Namespace::local(), runtime.visible_namespaces().to_vec())
        .unwrap();
    for (index, (verb, outcome, class)) in [
        ("search", EventOutcome::Error, Some("storage")),
        ("search", EventOutcome::Denied, Some("policy_refusal")),
        ("get", EventOutcome::Error, Some("storage")),
        ("get", EventOutcome::Error, Some("future_class")),
        ("get", EventOutcome::Denied, None),
        ("update", EventOutcome::Success, Some("storage")),
    ]
    .into_iter()
    .enumerate()
    {
        let mut event = audit(outcome, json!({"error_class": class}), SINCE + index as i64);
        event.verb = verb.into();
        seed(&runtime, event).await;
    }
    let mut non_audit = audit(
        EventOutcome::Error,
        json!({"error_class": "internal"}),
        SINCE + 7,
    );
    non_audit.kind = EventKind::SearchExecuted;
    seed(&runtime, non_audit).await;

    let mut params = json!({
        "since": crate::micros_to_iso(SINCE),
        "until": crate::micros_to_iso(SINCE + 8),
        "group_by": ["verb", "error_class"]
    });
    for exhaustive in [false, true] {
        params["exhaustive"] = json!(exhaustive);
        let reply = runtime
            .read_event_counts(&token, params.clone())
            .await
            .unwrap();
        assert_eq!(reply["truncated"], false);
        assert_eq!(
            reply["counts_by_verb_and_error_class"],
            json!({
                "search": {"storage": 1, "policy_refusal": 1},
                "get": {"storage": 1, "unclassified": 2}
            })
        );
        assert_eq!(
            reply["counts_by_error_class"],
            json!({"storage": 2, "policy_refusal": 1})
        );
        assert_eq!(reply["unclassified_error_count"], 2);
        assert!(reply
            .get("counts_by_verb_and_error_class_page_scoped")
            .is_none());
    }

    for invalid in [
        json!(["error_class", "verb"]),
        json!(["verb", "error_class", "error_class"]),
        json!(["verb", "unknown"]),
    ] {
        params["group_by"] = invalid;
        assert!(matches!(
            runtime.read_event_counts(&token, params.clone()).await,
            Err(crate::RuntimeError::InvalidInput(_))
        ));
    }
}

// Reproduce a live-window shortfall: admission observes one more audit row than
// the following real store walk. This is a stale count, not a synthetic payload.
struct StaleTotal {
    inner: Arc<dyn EventStore>,
    queries: AtomicUsize,
}

#[async_trait::async_trait]
impl EventStore for StaleTotal {
    async fn append_event(&self, _: Event) -> StorageResult<()> {
        panic!("read-only wrapper")
    }
    async fn append_events(&self, _: Vec<Event>) -> StorageResult<BatchWriteSummary> {
        panic!("read-only wrapper")
    }
    async fn get_event(&self, _: Uuid) -> StorageResult<Option<Event>> {
        panic!("walk must query pages")
    }
    async fn query_events(
        &self,
        filter: EventFilter,
        page: PageRequest,
    ) -> StorageResult<Page<Event>> {
        self.queries.fetch_add(1, Ordering::Relaxed);
        self.inner.query_events(filter, page).await
    }
    async fn count_events(&self, filter: EventFilter) -> StorageResult<u64> {
        self.inner.count_events(filter).await
    }
    async fn count_events_grouped(
        &self,
        filter: EventFilter,
        group_by: EventGroupBy,
    ) -> StorageResult<BTreeMap<String, u64>> {
        assert!(matches!(group_by, EventGroupBy::Kind));
        let mut counts = self.inner.count_events_grouped(filter, group_by).await?;
        *counts.entry("audit".into()).or_default() += 1;
        Ok(counts)
    }
}

#[tokio::test]
async fn bounded_and_exhaustive_shortfalls_use_only_page_scoped_error_keys() {
    let runtime = fixture();
    for (outcome, payload, at) in [
        (
            EventOutcome::Error,
            json!({"error_class": "storage"}),
            SINCE + 3,
        ),
        (
            EventOutcome::Denied,
            json!({"error_class": "future_class"}),
            SINCE + 2,
        ),
        (
            EventOutcome::Success,
            json!({"error_class": "internal"}),
            SINCE + 1,
        ),
    ] {
        seed(&runtime, audit(outcome, payload, at)).await;
    }
    let store = runtime.backend().events_for_namespace("local").unwrap();
    let filter = EventFilter {
        kinds: vec![EventKind::Audit],
        ..EventFilter::default()
    };
    let (items, total, truncated) = fetch_event_counts_window(store.as_ref(), &filter, false, 1)
        .await
        .unwrap();
    assert_eq!((items.len(), total, truncated), (1, 3, true));
    let mut counts = EventCountsAccumulator::new(None, Some(EventCountGroupBy::VerbErrorClass));
    for event in &items {
        counts.observe(event);
    }
    let mut bounded = json!({});
    counts.add_to_result(&mut bounded, truncated);
    assert_eq!(
        bounded["counts_by_error_class_page_scoped"],
        json!({"storage": 1})
    );
    assert_eq!(bounded["unclassified_error_count_page_scoped"], 0);
    assert_eq!(
        bounded["counts_by_verb_and_error_class_page_scoped"],
        json!({"test.audit": {"storage": 1}})
    );
    assert!(bounded.get("counts_by_verb_and_error_class").is_none());
    assert!(bounded.get("counts_by_error_class").is_none());
    assert!(bounded.get("unclassified_error_count").is_none());

    let stale = StaleTotal {
        inner: store.clone(),
        queries: AtomicUsize::new(0),
    };
    let mut counts = EventCountsAccumulator::new(None, Some(EventCountGroupBy::VerbErrorClass));
    let result = fold_event_counts_window_exhaustive(&stale, &filter, 2, 10, &mut counts)
        .await
        .unwrap();
    assert_eq!(result, (3, 4, true));
    assert!(
        stale.queries.load(Ordering::Relaxed) >= 2,
        "must fold more than one real page"
    );
    let mut folded = json!({});
    counts.add_to_result(&mut folded, result.2);
    assert_eq!(
        folded["counts_by_error_class_page_scoped"],
        json!({"storage": 1})
    );
    assert_eq!(folded["unclassified_error_count_page_scoped"], 1);
    assert_eq!(
        folded["counts_by_verb_and_error_class_page_scoped"],
        json!({"test.audit": {"storage": 1, "unclassified": 1}})
    );
    assert!(folded.get("counts_by_verb_and_error_class").is_none());
    assert!(folded.get("counts_by_error_class").is_none());
    assert!(folded.get("unclassified_error_count").is_none());
}
