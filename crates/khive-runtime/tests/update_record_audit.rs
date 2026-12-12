//! Exercise the two dispatch audit callers with a controlled normalized result.
//! Real KG mutation semantics are covered by the owning pack's update audit tests.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use async_trait::async_trait;
use khive_gate::{Gate, GateDecision, GateError, GateRequest};
use khive_runtime::pack::{HandlerDef, PackRuntime};
use khive_runtime::runtime::NamespaceToken;
use khive_runtime::usage::{scope, UsageContext};
use khive_runtime::{KhiveRuntime, RuntimeError, VerbRegistry, VerbRegistryBuilder};
use khive_storage::{Event, EventFilter, EventStore, PageRequest};
use khive_types::{EventKind, EventOutcome, Namespace, Pack, VerbCategory, Visibility};
use serde_json::{json, Value};

struct UpdateResult {
    result: Value,
    fail: bool,
    calls: Arc<AtomicUsize>,
}

impl Pack for UpdateResult {
    const NAME: &'static str = "kg";
    const NOTE_KINDS: &'static [&'static str] = &[];
    const ENTITY_KINDS: &'static [&'static str] = &[];
    const HANDLERS: &'static [HandlerDef] = &[HandlerDef {
        name: "update",
        description: "normalized update result fixture",
        visibility: Visibility::Verb,
        category: VerbCategory::Declaration,
        params: &[],
    }];
}

#[async_trait]
impl PackRuntime for UpdateResult {
    fn name(&self) -> &str {
        Self::NAME
    }
    fn note_kinds(&self) -> &'static [&'static str] {
        Self::NOTE_KINDS
    }
    fn entity_kinds(&self) -> &'static [&'static str] {
        Self::ENTITY_KINDS
    }
    fn handlers(&self) -> &'static [HandlerDef] {
        Self::HANDLERS
    }
    async fn dispatch(
        &self,
        _: &str,
        _: Value,
        _: &VerbRegistry,
        _: &NamespaceToken,
    ) -> Result<Value, RuntimeError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if self.fail {
            Err(RuntimeError::NotFound("private-record".into()))
        } else {
            Ok(self.result.clone())
        }
    }
}

fn registry(
    result: Value,
    fail: bool,
    gate: Option<Arc<dyn Gate>>,
    calls: Arc<AtomicUsize>,
) -> (VerbRegistry, Arc<dyn EventStore>) {
    let runtime = KhiveRuntime::memory().unwrap();
    let token = runtime.authorize(Namespace::local()).unwrap();
    let events = runtime.events(&token).unwrap();
    let mut builder = VerbRegistryBuilder::new();
    builder.register(UpdateResult {
        result,
        fail,
        calls,
    });
    builder.with_event_store(events.clone());
    if let Some(gate) = gate {
        builder.with_gate(gate);
    }
    (builder.build().unwrap(), events)
}

async fn audit(events: &Arc<dyn EventStore>) -> Event {
    let mut rows = events
        .query_events(
            EventFilter {
                kinds: vec![EventKind::Audit],
                verbs: vec!["update".into()],
                ..Default::default()
            },
            PageRequest {
                offset: 0,
                limit: 10,
            },
        )
        .await
        .unwrap()
        .items;
    assert_eq!(rows.len(), 1, "exactly one audit row per dispatch");
    rows.pop().unwrap()
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn ordinary_and_intercepted_updates_persist_equal_sizes_without_changing_usage() {
    for (properties, expected_bytes) in [
        (Value::Null, 0),
        (json!({}), 2),
        (json!({"label": "naïve"}), 18),
        (json!({"nested": null}), 15),
    ] {
        let result = json!({
            "id": "private-record", "kind": "observation", "name": "title",
            "content": "naïve", "properties": properties,
            "indexing": {"outside_properties": true}
        });
        let mut records = Vec::new();
        for intercepted in [false, true] {
            let calls = Arc::new(AtomicUsize::new(0));
            let (registry, events) = registry(result.clone(), false, None, calls.clone());
            let usage = UsageContext::new();
            let returned = scope(usage.clone(), async {
                if intercepted {
                    registry
                        .dispatch_intercepted_with_identity("update", &json!({}), None, |_| async {
                            calls.fetch_add(1, Ordering::SeqCst);
                            Ok(result.clone())
                        })
                        .await
                } else {
                    registry.dispatch("update", json!({})).await
                }
            })
            .await
            .unwrap();
            let shipped = usage.shipping_snapshot().unwrap();
            assert_eq!(returned, result);
            assert_eq!(calls.load(Ordering::SeqCst), 1);
            let row = audit(&events).await;
            assert_eq!(row.outcome, EventOutcome::Success);
            let record = &row.payload["resource"]["record"];
            assert_eq!(
                record,
                &json!({
                    "kind": "observation", "text_bytes": 11,
                    "properties_bytes": expected_bytes
                })
            );
            assert_eq!(row.payload["resource"]["units"], shipped);
            assert!(shipped.as_object().unwrap().keys().all(|key| [
                "embed_calls",
                "fts_passes",
                "vector_passes",
                "graph_hops",
                "db_round_trips",
                "ann_jobs_consumed",
                "event_rows"
            ]
            .contains(&key.as_str())));
            records.push(record.clone());
        }
        assert_eq!(records[0], records[1]);
    }
}

#[derive(Debug)]
struct Deny;

impl Gate for Deny {
    fn check(&self, _: &GateRequest) -> Result<GateDecision, GateError> {
        Ok(GateDecision::deny("fixture refusal"))
    }
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn failed_and_gate_denied_updates_do_not_persist_successful_record_enrichment() {
    for denied in [false, true] {
        for intercepted in [false, true] {
            let calls = Arc::new(AtomicUsize::new(0));
            let gate = denied.then(|| Arc::new(Deny) as Arc<dyn Gate>);
            let (registry, events) = registry(
                json!({"kind": "concept", "properties": {"label": "naïve"}}),
                true,
                gate,
                calls.clone(),
            );
            let result = if intercepted {
                registry
                    .dispatch_intercepted_with_identity("update", &json!({}), None, |_| async {
                        calls.fetch_add(1, Ordering::SeqCst);
                        Err(RuntimeError::NotFound("private-record".into()))
                    })
                    .await
            } else {
                registry.dispatch("update", json!({})).await
            };
            let row = audit(&events).await;
            if denied {
                assert!(matches!(result, Err(RuntimeError::PermissionDenied { .. })));
                assert_eq!(row.outcome, EventOutcome::Denied);
                assert_eq!(calls.load(Ordering::SeqCst), 0);
            } else {
                assert!(matches!(result, Err(RuntimeError::NotFound(_))));
                assert_eq!(row.outcome, EventOutcome::Error);
                assert_eq!(calls.load(Ordering::SeqCst), 1);
            }
            assert!(row.payload["resource"].get("record").is_none());
        }
    }
}
