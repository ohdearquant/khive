use std::collections::BTreeMap;

use khive_storage::Event;
use khive_types::{EventKind, EventOutcome};
use serde_json::{json, Value};

use crate::gtd_audit::{
    is_gtd_write_verb, GtdDiagnostic, GtdWrite, GtdWriteEvidence, DIAGNOSTIC_KEY,
};

use super::counts::truncatable_total_key;

type TransitionGroup = (Option<String>, String, Option<String>);

#[derive(Default)]
pub(super) struct GtdTransitionCounts {
    transitions: BTreeMap<TransitionGroup, u64>,
    missing: u64,
    settlement_unknown: u64,
    withheld: u64,
}

impl GtdTransitionCounts {
    pub(super) fn observe(&mut self, event: &Event) {
        if let Some(evidence) = GtdWriteEvidence::read(event) {
            let (from, to) = match evidence.write {
                GtdWrite::Assignment { to_status } => (None, to_status),
                GtdWrite::Transition {
                    from_status,
                    to_status,
                }
                | GtdWrite::Completion {
                    from_status,
                    to_status,
                } if from_status != to_status => (Some(from_status), to_status),
                GtdWrite::Transition { .. } | GtdWrite::Completion { .. } => {
                    self.missing += 1;
                    return;
                }
                GtdWrite::AssignmentReplay
                | GtdWrite::Annotation
                | GtdWrite::Revisit
                | GtdWrite::Repair { .. } => return,
            };
            *self
                .transitions
                .entry((from, to, evidence.actor))
                .or_default() += 1;
            return;
        }

        if event.kind != EventKind::Audit || !is_gtd_write_verb(&event.verb) {
            return;
        }
        if event.outcome == EventOutcome::Denied
            || matches!(
                event.payload.get("decision").and_then(Value::as_str),
                Some("deny" | "gate_unavailable")
            )
        {
            return;
        }
        let diagnostic = event
            .payload
            .get(DIAGNOSTIC_KEY)
            .and_then(|value| serde_json::from_value::<GtdDiagnostic>(value.clone()).ok());
        match diagnostic {
            Some(GtdDiagnostic::Linked {
                event_ids,
                withheld_event_count,
                settlement_unknown,
            }) if !event_ids.is_empty() => {
                self.withheld += withheld_event_count.unwrap_or(0);
                self.settlement_unknown += u64::from(settlement_unknown.unwrap_or(false));
            }
            Some(GtdDiagnostic::Withheld {
                withheld_event_count,
                settlement_unknown,
            }) if withheld_event_count > 0 => {
                self.withheld += withheld_event_count;
                self.settlement_unknown += u64::from(settlement_unknown.unwrap_or(false));
            }
            Some(GtdDiagnostic::SettlementUnknown) => self.settlement_unknown += 1,
            Some(GtdDiagnostic::NoLifecycleChange { .. }) => {}
            _ => self.missing += 1,
        }
    }

    pub(super) fn add_to_result(self, result: &mut Value, truncated: bool) {
        let groups: Vec<_> = self
            .transitions
            .into_iter()
            .map(|((from, to, actor), count)| {
                json!({"from_status": from, "to_status": to, "actor": actor, "count": count})
            })
            .collect();
        result[truncatable_total_key("counts_by_transition_and_actor", truncated)] = json!(groups);
        result[truncatable_total_key("missing_transition_evidence", truncated)] =
            json!({"count": self.missing, "commit": "unknown", "transition": "unknown"});
        result[truncatable_total_key("settlement_unknown_count", truncated)] =
            json!(self.settlement_unknown);
        result[truncatable_total_key("withheld_gtd_write_event_count", truncated)] =
            json!(self.withheld);
    }
}

#[cfg(test)]
mod tests {
    use super::super::counts::fetch_event_counts_window;
    use super::*;
    use crate::{KhiveRuntime, Namespace, RuntimeConfig};
    use khive_storage::EventFilter;
    use khive_types::SubstrateKind;
    use uuid::Uuid;

    fn audit(outcome: EventOutcome, payload: Value) -> Event {
        Event::new(
            "local",
            "gtd.transition",
            EventKind::Audit,
            SubstrateKind::Event,
            "actor:auditor",
        )
        .with_outcome(outcome)
        .with_payload(payload)
    }

    fn domain(kind: EventKind, verb: &str, mut facts: Value) -> Event {
        let task_id = Uuid::new_v4();
        facts["task_id"] = json!(task_id);
        Event::new("local", verb, kind, SubstrateKind::Note, "actor:auditor")
            .with_target(task_id)
            .with_payload(json!({"gtd_write": facts}))
    }

    #[test]
    fn gtd_group_distinguishes_unknown_settlement_withheld_and_unattributed() {
        let assigned = domain(
            EventKind::NoteCreated,
            "gtd.assign",
            json!({
                "kind":"assignment", "to_status":"inbox", "actor":"actor:auditor",
            }),
        );
        let changed = domain(
            EventKind::TaskTransitioned,
            "gtd.transition",
            json!({
                "kind":"transition", "from_status":"inbox", "to_status":"next",
            }),
        );
        let linked = audit(
            EventOutcome::Error,
            json!({
                "gtd_write_diagnostic": {
                    "kind":"linked", "event_ids":[changed.id], "withheld_event_count":2,
                    "settlement_unknown":true,
                },
            }),
        );
        let withheld = audit(
            EventOutcome::Error,
            json!({
                "gtd_write_diagnostic":{"kind":"withheld", "withheld_event_count":3},
            }),
        );
        let empty_link = audit(
            EventOutcome::Error,
            json!({"gtd_write_diagnostic":{"kind":"linked", "event_ids":[]}}),
        );
        let empty_withheld = audit(
            EventOutcome::Error,
            json!({"gtd_write_diagnostic":{"kind":"withheld", "withheld_event_count":0}}),
        );
        let unknown = audit(
            EventOutcome::Error,
            json!({
                "gtd_write_diagnostic":{"kind":"settlement_unknown"},
            }),
        );
        let missing_success = audit(EventOutcome::Success, json!({"decision":"allow"}));
        let missing_handler_failure = audit(EventOutcome::Error, json!({"decision":"allow"}));
        let denied = audit(EventOutcome::Denied, json!({"decision":"deny"}));
        let unavailable = audit(EventOutcome::Error, json!({"decision":"gate_unavailable"}));
        let noop = audit(
            EventOutcome::Success,
            json!({
                "gtd_write_diagnostic":{"kind":"no_lifecycle_change","reason":"same_status_noop"},
            }),
        );
        let repair = domain(
            EventKind::NoteUpdated,
            "gtd.repair",
            json!({
                "kind":"repair", "from_status":"archived", "to_status":"done",
            }),
        );
        let mut counts = GtdTransitionCounts::default();
        for row in [
            assigned,
            changed,
            linked,
            withheld,
            empty_link,
            empty_withheld,
            unknown,
            missing_success,
            missing_handler_failure,
            denied,
            unavailable,
            noop,
            repair,
        ] {
            counts.observe(&row);
        }
        let mut result = json!({});
        counts.add_to_result(&mut result, false);
        assert_eq!(
            result,
            json!({
                "counts_by_transition_and_actor":[
                    {"from_status":null,"to_status":"inbox","actor":"actor:auditor","count":1},
                    {"from_status":"inbox","to_status":"next","actor":null,"count":1},
                ],
                "missing_transition_evidence":{"count":4,"commit":"unknown","transition":"unknown"},
                "settlement_unknown_count":2,
                "withheld_gtd_write_event_count":5,
            })
        );
    }

    #[tokio::test]
    async fn gtd_sample_groups_match_the_same_authorized_event_page() {
        let runtime = KhiveRuntime::new(RuntimeConfig {
            db_path: None,
            actor_id: Some("auditor".into()),
            ..RuntimeConfig::no_embeddings()
        })
        .unwrap();
        let token = runtime.authorize(Namespace::local()).unwrap();
        let store = runtime.backend().events_for_namespace("local").unwrap();
        let mut assigned = domain(
            EventKind::NoteCreated,
            "gtd.assign",
            json!({
                "kind":"assignment", "to_status":"next", "actor":"actor:auditor",
            }),
        );
        assigned.created_at = 1_000_002;
        let mut legacy = audit(EventOutcome::Error, json!({"decision":"allow"}));
        legacy.created_at = 1_000_003;
        let mut too_old_for_sample = assigned.clone();
        too_old_for_sample.id = Uuid::new_v4();
        too_old_for_sample.created_at = 1_000_001;
        for row in [too_old_for_sample, legacy, assigned] {
            store.append_event(row).await.unwrap();
        }
        let (sample, window_total, truncated) = fetch_event_counts_window(
            store.as_ref(),
            &EventFilter {
                actors: vec!["actor:auditor".into()],
                ..Default::default()
            },
            false,
            2,
        )
        .await
        .unwrap();
        assert!(truncated);
        assert_eq!(window_total, 3);

        let page = runtime
            .read_event_page_response(
                &token,
                json!({
                    "since": crate::micros_to_iso(1_000_002),
                    "until": crate::micros_to_iso(1_000_010),
                }),
            )
            .await
            .unwrap();
        assert_eq!(page["count"], 2);
        let ids: Vec<_> = sample.iter().rev().map(|row| json!(row.id)).collect();
        assert_eq!(
            page["events"]
                .as_array()
                .unwrap()
                .iter()
                .map(|row| row["id"].clone())
                .collect::<Vec<_>>(),
            ids,
        );

        let mut counts = GtdTransitionCounts::default();
        for row in sample {
            counts.observe(&row);
        }
        let mut result = json!({});
        counts.add_to_result(&mut result, truncated);
        assert!(result.get("counts_by_transition_and_actor").is_none());
        assert_eq!(
            result["counts_by_transition_and_actor_page_scoped"],
            json!([
                {"from_status":null,"to_status":"next","actor":"actor:auditor","count":1},
            ])
        );
        assert_eq!(
            result["missing_transition_evidence_page_scoped"]["count"],
            1
        );
        assert_eq!(result["settlement_unknown_count_page_scoped"], 0);
        assert_eq!(result["withheld_gtd_write_event_count_page_scoped"], 0);
    }
}
