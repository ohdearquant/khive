//! Serving evidence for the post-dispatch hook when recall returns selected fields.

use std::cell::RefCell;
use std::future::Future;

use khive_storage::Event;
use serde_json::{Map, Value};
use uuid::Uuid;

pub(crate) struct RecallHookEvidence {
    target_id: Option<Uuid>,
    served_by_profile_id: Option<String>,
    serve_attribution: Option<String>,
}

impl RecallHookEvidence {
    fn from_row(row: Option<&Value>) -> Self {
        let string = |key| row.and_then(|hit| hit.get(key)).and_then(Value::as_str);
        Self {
            target_id: string("id").and_then(|id| id.parse().ok()),
            served_by_profile_id: string("served_by_profile_id").map(str::to_owned),
            serve_attribution: string("serve_attribution").map(str::to_owned),
        }
    }

    pub(crate) fn from_result(result: &Value) -> Self {
        let rows = result
            .as_array()
            .or_else(|| result.get("results").and_then(Value::as_array));
        Self::from_row(rows.and_then(|hits| hits.first()))
    }

    pub(crate) fn attach(self, mut event: Event) -> Event {
        if let Some(target_id) = self.target_id {
            event = event.with_target(target_id);
        }
        let mut payload = Map::new();
        if let Some(profile_id) = self.served_by_profile_id {
            payload.insert("served_by_profile_id".into(), Value::String(profile_id));
        }
        if let Some(attribution) = self.serve_attribution {
            payload.insert("serve_attribution".into(), Value::String(attribution));
        }
        event.with_payload(Value::Object(payload))
    }
}

tokio::task_local! {
    static CURRENT: Option<RefCell<Option<RecallHookEvidence>>>;
}

pub(crate) async fn capture<F: Future>(
    enabled: bool,
    future: F,
) -> (F::Output, Option<RecallHookEvidence>) {
    if !enabled && !CURRENT.try_with(Option::is_some).unwrap_or(false) {
        return (future.await, None);
    }
    // A nested dispatch without its own recorder masks the parent's slot.
    let recorder = enabled.then(|| RefCell::new(None));
    CURRENT
        .scope(recorder, async {
            let result = future.await;
            let evidence = CURRENT.with(|slot| slot.as_ref().and_then(RefCell::take));
            (result, evidence)
        })
        .await
}

/// Record the first served recall row before projection. The active dispatch
/// retains only its parsed target and serving attribution for its observer.
pub fn record_first_row(row: Option<&Value>) {
    let _ = CURRENT.try_with(|slot| {
        if let Some(slot) = slot {
            *slot.borrow_mut() = Some(RecallHookEvidence::from_row(row));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use khive_storage::SubstrateKind;
    use khive_types::EventKind;
    use serde_json::json;

    #[test]
    fn malformed_id_keeps_legacy_non_target_hook_payload() {
        let event = Event::new(
            "local",
            "memory.recall",
            EventKind::Audit,
            SubstrateKind::Event,
            "memory",
        );
        let result = json!({"results": [{
            "id": "12345678", "served_by_profile_id": "profile-name",
            "serve_attribution": "profile", "content": "private content",
        }]});
        let event = RecallHookEvidence::from_result(&result).attach(event);
        assert_eq!(event.target_id, None);
        assert_eq!(
            event.payload,
            json!({
                "served_by_profile_id": "profile-name", "serve_attribution": "profile",
            })
        );
    }

    #[tokio::test]
    async fn projection_evidence_is_scoped_to_its_dispatch() {
        let first = Uuid::from_u128(1);
        let second = Uuid::from_u128(2);
        let nested = Uuid::from_u128(3);
        let barrier = tokio::sync::Barrier::new(2);
        let ((_, a), (_, b)) = tokio::join!(
            capture(true, async {
                record_first_row(Some(&json!({"id": first})));
                let (_, disabled) = capture(false, async {
                    record_first_row(Some(&json!({"id": nested})));
                })
                .await;
                assert!(disabled.is_none());
                let (_, enabled) = capture(true, async {
                    record_first_row(Some(&json!({"id": nested})));
                })
                .await;
                assert_eq!(enabled.unwrap().target_id, Some(nested));
                barrier.wait().await;
            }),
            capture(true, async {
                record_first_row(Some(&json!({"id": second})));
                barrier.wait().await;
            })
        );
        assert_eq!(a.unwrap().target_id, Some(first));
        assert_eq!(b.unwrap().target_id, Some(second));
    }
}
