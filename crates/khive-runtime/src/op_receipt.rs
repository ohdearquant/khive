//! The per-operation receipt channel (ADR-180 Amendment 9 item 11).
//!
//! A handler that writes a record under an id it minted before it acted reports
//! that id here, and the request layer that scoped the operation places it on
//! the operation's entry as `receipt`, beside `result`. `result` stays the
//! handler's answer unchanged, so `$prev` never resolves to the receipt. A
//! handler whose record could not be written after the work ran reports that
//! instead, and the entry carries `receipt: null` and the handler's advisory.
//!
//! Outside a scope a report is dropped: a caller that dispatches through the
//! verb registry directly gets the result alone, and the record, when it was
//! written, is still found by listing events.

use std::future::Future;
use std::sync::{Arc, Mutex, PoisonError};

use serde_json::{json, Value};

/// What one operation reported for its entry.
#[derive(Clone, Debug, PartialEq)]
pub enum OpReceipt {
    /// The operation's record was written; `kind` names its event kind and
    /// `id` is the id `get` reads it back by.
    Written { kind: &'static str, id: String },
    /// The work ran, but its record could not be written. The advisory says so
    /// and names what the caller can read back instead.
    Unrecorded { advisory: Value },
}

/// One operation's receipt, shared between the layer that scoped it and the
/// handler that reports into it.
#[derive(Clone, Debug, Default)]
pub struct ReceiptSlot(Arc<Mutex<Option<OpReceipt>>>);

impl ReceiptSlot {
    pub fn new() -> Self {
        Self::default()
    }

    /// The receipt reported in this slot's scope, if any, leaving it empty.
    pub fn take(&self) -> Option<OpReceipt> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).take()
    }

    /// Place the reported receipt on an operation entry: `receipt` with the
    /// record's kind and id, or `receipt: null` with the advisory appended to
    /// the entry's `advisories`. An entry nothing was reported for is left as
    /// it is, with no `receipt` key.
    pub fn stamp(&self, entry: &mut Value) {
        let Some(receipt) = self.take() else {
            return;
        };
        let Value::Object(map) = entry else {
            return;
        };
        match receipt {
            OpReceipt::Written { kind, id } => {
                map.insert("receipt".to_string(), json!({"kind": kind, "id": id}));
            }
            OpReceipt::Unrecorded { advisory } => {
                map.insert("receipt".to_string(), Value::Null);
                match map.get_mut("advisories").and_then(Value::as_array_mut) {
                    Some(advisories) => advisories.push(advisory),
                    None => {
                        map.insert("advisories".to_string(), Value::Array(vec![advisory]));
                    }
                }
            }
        }
    }
}

tokio::task_local! {
    static SLOT: ReceiptSlot;
}

/// Run one operation with `slot` as its receipt channel.
///
/// A plain function rather than an `async fn`: the operation's future is
/// moved straight into the task-local future, so the wrapper adds no second
/// copy of it to the caller's state. The dispatch future it wraps is large,
/// and an extra copy overflows a worker thread's stack in an unoptimised
/// build.
pub fn scope<F: Future>(slot: ReceiptSlot, operation: F) -> impl Future<Output = F::Output> {
    SLOT.scope(slot, operation)
}

/// Report the current operation's receipt. A later report in the same scope
/// replaces an earlier one; outside a scope the report is dropped.
pub fn report(receipt: OpReceipt) {
    let _ = SLOT.try_with(|slot| {
        *slot.0.lock().unwrap_or_else(PoisonError::into_inner) = Some(receipt);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_written_receipt_sits_beside_the_result() {
        let slot = ReceiptSlot::new();
        scope(slot.clone(), async {
            report(OpReceipt::Written {
                kind: "tool_called",
                id: "r-1".into(),
            });
        })
        .await;
        let mut entry = json!({"ok": true, "tool": "tool.call", "result": {"n": 1}});
        slot.stamp(&mut entry);
        assert_eq!(
            entry["receipt"],
            json!({"kind": "tool_called", "id": "r-1"})
        );
        assert_eq!(entry["result"], json!({"n": 1}));
        assert!(entry.get("advisories").is_none(), "{entry}");
        // The slot is drained: a second stamp adds nothing.
        let mut again = json!({"ok": true});
        slot.stamp(&mut again);
        assert!(again.get("receipt").is_none(), "{again}");
    }

    #[tokio::test]
    async fn an_unrecorded_receipt_is_null_with_its_advisory_appended() {
        let slot = ReceiptSlot::new();
        let advisory = json!({"code": "record_failed"});
        scope(slot.clone(), async {
            report(OpReceipt::Unrecorded {
                advisory: advisory.clone(),
            });
        })
        .await;
        let earlier = json!({"code": "earlier"});
        let mut entry = json!({"ok": true, "result": {}, "advisories": [earlier]});
        slot.stamp(&mut entry);
        assert!(entry["receipt"].is_null(), "{entry}");
        assert_eq!(entry["advisories"], json!([earlier, advisory]));

        let slot = ReceiptSlot::new();
        scope(slot.clone(), async {
            report(OpReceipt::Unrecorded {
                advisory: advisory.clone(),
            });
        })
        .await;
        let mut bare = json!({"ok": true, "result": {}});
        slot.stamp(&mut bare);
        assert_eq!(bare["advisories"], json!([advisory]));
    }

    #[tokio::test]
    async fn an_operation_that_reports_nothing_gets_no_receipt_key() {
        let slot = ReceiptSlot::new();
        scope(slot.clone(), async {}).await;
        let mut entry = json!({"ok": true, "result": {}});
        slot.stamp(&mut entry);
        assert_eq!(entry, json!({"ok": true, "result": {}}));
    }

    #[tokio::test]
    async fn a_report_outside_any_scope_is_dropped() {
        report(OpReceipt::Written {
            kind: "tool_called",
            id: "unscoped".into(),
        });
        let slot = ReceiptSlot::new();
        scope(slot.clone(), async {}).await;
        assert_eq!(slot.take(), None);
    }
}
