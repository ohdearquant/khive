//! [`EventStore`] on Postgres. Event append operations are served; read, query and count
//! operations refuse by name until the change that serves them.

use async_trait::async_trait;
use khive_storage::{
    BatchWriteSummary, Event, EventFilter, EventObservation, EventStore, ObservationRole, Page,
    PageRequest, ReferentKind, StorageCapability, StorageError, StorageResult, SubstrateKind,
};
use khive_types::{EventKind, Id128};
use tokio_postgres::types::Type;
use uuid::Uuid;

use crate::stores::{unserved, PgTx, PostgresStores};
use crate::write_unit::PgWriteUnit;

const CAPABILITY: StorageCapability = StorageCapability::Events;

fn failed(operation: &'static str) -> impl Fn(tokio_postgres::Error) -> StorageError {
    move |error| StorageError::driver(CAPABILITY, operation, error)
}

fn invalid_input(operation: &'static str, message: impl Into<String>) -> StorageError {
    StorageError::InvalidInput {
        capability: CAPABILITY,
        operation: operation.into(),
        message: message.into(),
    }
}

fn invalid_payload(
    operation: &'static str,
    kind: EventKind,
    field: &'static str,
    reason: impl std::fmt::Display,
) -> StorageError {
    invalid_input(
        operation,
        format!("invalid payload for {}.{field}: {reason}", kind.name()),
    )
}

fn validate_event(event: &Event, operation: &'static str) -> StorageResult<Option<i64>> {
    if event.op_index.is_some() != event.ref_resolution.is_some() {
        return Err(invalid_input(
            operation,
            "event operation attribution must be present or absent together",
        ));
    }
    event
        .profile_state_version
        .map(|version| {
            i64::try_from(version).map_err(|_| {
                invalid_input(
                    operation,
                    format!("profile_state_version {version} exceeds i64::MAX"),
                )
            })
        })
        .transpose()
}

fn payload_uuid_array_opt(
    event: &Event,
    field: &'static str,
    operation: &'static str,
) -> StorageResult<Option<Vec<Uuid>>> {
    let Some(values) = event.payload.get(field) else {
        return Ok(None);
    };
    let Some(array) = values.as_array() else {
        return Err(invalid_payload(
            operation,
            event.kind,
            field,
            "expected array",
        ));
    };
    array
        .iter()
        .map(|value| {
            value
                .as_str()
                .ok_or_else(|| {
                    invalid_payload(operation, event.kind, field, "expected UUID string")
                })
                .and_then(|text| {
                    Uuid::parse_str(text)
                        .map_err(|error| invalid_payload(operation, event.kind, field, error))
                })
        })
        .collect::<StorageResult<Vec<_>>>()
        .map(Some)
}

fn payload_uuid_array(
    event: &Event,
    field: &'static str,
    operation: &'static str,
) -> StorageResult<Vec<Uuid>> {
    Ok(payload_uuid_array_opt(event, field, operation)?.unwrap_or_default())
}

fn payload_final_scores_uuid_array_opt(
    event: &Event,
    field: &'static str,
    operation: &'static str,
) -> StorageResult<Option<Vec<Uuid>>> {
    let Some(values) = event.payload.get(field) else {
        return Ok(None);
    };
    let tuples: Vec<(Id128, f32)> = serde_json::from_value(values.clone())
        .map_err(|error| invalid_payload(operation, event.kind, field, error))?;
    tuples
        .into_iter()
        .map(|(id, score)| {
            if !score.is_finite() {
                return Err(invalid_payload(
                    operation,
                    event.kind,
                    field,
                    "score is not finite",
                ));
            }
            Ok(Uuid::from_bytes(*id.as_bytes()))
        })
        .collect::<StorageResult<Vec<_>>>()
        .map(Some)
}

fn payload_reranked_uuid_array_opt(
    event: &Event,
    field: &'static str,
    operation: &'static str,
) -> StorageResult<Option<Vec<Uuid>>> {
    let Some(values) = event.payload.get(field) else {
        return Ok(None);
    };
    let tuples: Vec<(Id128, Vec<(String, f32)>)> = serde_json::from_value(values.clone())
        .map_err(|error| invalid_payload(operation, event.kind, field, error))?;
    tuples
        .into_iter()
        .map(|(id, scores)| {
            if !scores.iter().all(|(_, score)| score.is_finite()) {
                return Err(invalid_payload(
                    operation,
                    event.kind,
                    field,
                    "score is not finite",
                ));
            }
            Ok(Uuid::from_bytes(*id.as_bytes()))
        })
        .collect::<StorageResult<Vec<_>>>()
        .map(Some)
}

fn payload_uuid(
    event: &Event,
    field: &'static str,
    operation: &'static str,
) -> StorageResult<Option<Uuid>> {
    let Some(value) = event.payload.get(field) else {
        return Ok(None);
    };
    let Some(text) = value.as_str() else {
        return Err(invalid_payload(
            operation,
            event.kind,
            field,
            "expected UUID string",
        ));
    };
    Uuid::parse_str(text)
        .map(Some)
        .map_err(|error| invalid_payload(operation, event.kind, field, error))
}

fn decode_candidate_observations(
    event: &Event,
    referent_kind: ReferentKind,
    operation: &'static str,
) -> StorageResult<Vec<EventObservation>> {
    let mut rows = Vec::new();
    for (position, entity_id) in payload_uuid_array(event, "candidates", operation)?
        .into_iter()
        .enumerate()
    {
        let position = u32::try_from(position).map_err(|_| {
            invalid_payload(
                operation,
                event.kind,
                "candidates[position]",
                "position out of u32 range",
            )
        })?;
        rows.push(EventObservation {
            event_id: event.id,
            entity_id,
            referent_kind,
            role: ObservationRole::Candidate,
            position,
        });
    }
    Ok(rows)
}

fn push_selected_observations(
    event: &Event,
    selected: Vec<Uuid>,
    referent_kind: ReferentKind,
    rows: &mut Vec<EventObservation>,
    operation: &'static str,
) -> StorageResult<()> {
    for (position, entity_id) in selected.into_iter().enumerate() {
        let position = u32::try_from(position).map_err(|_| {
            invalid_payload(
                operation,
                event.kind,
                "selected[position]",
                "position out of u32 range",
            )
        })?;
        rows.push(EventObservation {
            event_id: event.id,
            entity_id,
            referent_kind,
            role: ObservationRole::Selected,
            position,
        });
    }
    Ok(())
}

fn payload_link_referent_kind(
    event: &Event,
    field: &'static str,
    operation: &'static str,
) -> StorageResult<Option<ReferentKind>> {
    match event.payload.get(field) {
        None => Ok(Some(ReferentKind::Entity)),
        Some(value) => match value.as_str() {
            Some("entity") => Ok(Some(ReferentKind::Entity)),
            Some("note") => Ok(Some(ReferentKind::Note)),
            Some("edge") => Ok(Some(ReferentKind::Edge)),
            Some("event") => Ok(None),
            _ => Err(invalid_payload(
                operation,
                event.kind,
                field,
                "expected \"entity\", \"note\", \"edge\", or \"event\"",
            )),
        },
    }
}

fn decode_event_observations(
    event: &Event,
    operation: &'static str,
) -> StorageResult<Vec<EventObservation>> {
    match event.kind {
        EventKind::RerankExecuted => {
            let mut rows = decode_candidate_observations(event, ReferentKind::Note, operation)?;
            let selected = payload_final_scores_uuid_array_opt(event, "final_scores", operation)?
                .or(payload_reranked_uuid_array_opt(
                    event, "reranked", operation,
                )?)
                .unwrap_or_default();
            push_selected_observations(event, selected, ReferentKind::Note, &mut rows, operation)?;
            Ok(rows)
        }
        EventKind::RecallExecuted => {
            let mut rows = decode_candidate_observations(event, ReferentKind::Note, operation)?;
            let selected =
                payload_uuid_array_opt(event, "selected", operation)?.unwrap_or_default();
            push_selected_observations(event, selected, ReferentKind::Note, &mut rows, operation)?;
            Ok(rows)
        }
        EventKind::SearchExecuted => {
            if event.payload.as_object().is_none() {
                return Err(invalid_payload(
                    operation,
                    event.kind,
                    "payload",
                    "expected object",
                ));
            }
            let referent_kind = match event.payload.get("result_kind") {
                Some(serde_json::Value::String(kind)) if kind == "entity" => ReferentKind::Entity,
                Some(serde_json::Value::String(kind)) if kind == "note" => ReferentKind::Note,
                Some(serde_json::Value::String(_)) => {
                    return Err(invalid_payload(
                        operation,
                        event.kind,
                        "result_kind",
                        "expected \"entity\" or \"note\"",
                    ));
                }
                Some(_) => {
                    return Err(invalid_payload(
                        operation,
                        event.kind,
                        "result_kind",
                        "expected string \"entity\" or \"note\"",
                    ));
                }
                None => ReferentKind::Note,
            };
            let mut rows = decode_candidate_observations(event, referent_kind, operation)?;
            let selected =
                payload_uuid_array_opt(event, "selected", operation)?.unwrap_or_default();
            push_selected_observations(event, selected, referent_kind, &mut rows, operation)?;
            Ok(rows)
        }
        EventKind::LinkCreated => {
            let mut rows = Vec::new();
            let source_kind = payload_link_referent_kind(event, "source_kind", operation)?;
            let target_kind = payload_link_referent_kind(event, "target_kind", operation)?;
            if let Some(source) = payload_uuid(event, "source_id", operation)? {
                if let Some(referent_kind) = source_kind {
                    rows.push(EventObservation {
                        event_id: event.id,
                        entity_id: source,
                        referent_kind,
                        role: ObservationRole::Target,
                        position: 0,
                    });
                }
            }
            if let Some(target) = payload_uuid(event, "target_id", operation)? {
                if let Some(referent_kind) = target_kind {
                    rows.push(EventObservation {
                        event_id: event.id,
                        entity_id: target,
                        referent_kind,
                        role: ObservationRole::Target,
                        position: 1,
                    });
                }
            }
            if let Some(edge_id) = event.target_id.or(payload_uuid(event, "id", operation)?) {
                rows.push(EventObservation {
                    event_id: event.id,
                    entity_id: edge_id,
                    referent_kind: ReferentKind::Edge,
                    role: ObservationRole::Target,
                    position: 2,
                });
            }
            Ok(rows)
        }
        EventKind::EdgeUpdated | EventKind::EdgeDeleted => {
            let Some(edge_id) = event.target_id.or(payload_uuid(event, "id", operation)?) else {
                return Ok(Vec::new());
            };
            Ok(vec![EventObservation {
                event_id: event.id,
                entity_id: edge_id,
                referent_kind: ReferentKind::Edge,
                role: ObservationRole::Target,
                position: 0,
            }])
        }
        EventKind::EntityCreated
        | EventKind::EntityUpdated
        | EventKind::EntityDeleted
        | EventKind::NoteCreated
        | EventKind::NoteUpdated
        | EventKind::NoteDeleted
        | EventKind::TaskTransitioned => {
            let Some(entity_id) = event
                .target_id
                .or(payload_uuid(event, "target_id", operation)?)
            else {
                return Ok(Vec::new());
            };
            Ok(vec![EventObservation {
                event_id: event.id,
                entity_id,
                referent_kind: if event.substrate == SubstrateKind::Note {
                    ReferentKind::Note
                } else {
                    ReferentKind::Entity
                },
                role: ObservationRole::Target,
                position: 0,
            }])
        }
        EventKind::FeedbackExplicit => {
            let Some(entity_id) = event.target_id else {
                return Ok(Vec::new());
            };
            Ok(vec![EventObservation {
                event_id: event.id,
                entity_id,
                referent_kind: if event.substrate == SubstrateKind::Note {
                    ReferentKind::Note
                } else {
                    ReferentKind::Entity
                },
                role: ObservationRole::Signal,
                position: 0,
            }])
        }
        _ => Ok(Vec::new()),
    }
}

async fn execute_event_insert(
    tx: &mut PgTx<'_>,
    quoted_schema: &str,
    operation: &'static str,
    event: &Event,
) -> StorageResult<()> {
    let profile_state_version = validate_event(event, operation)?;
    let observations = decode_event_observations(event, operation)?;

    let id = event.id.to_string();
    let substrate = event.substrate.name();
    let kind = event.kind.name();
    let outcome = event.outcome.name();
    let payload = event.payload.to_string();
    let payload_schema_version = i64::from(event.payload_schema_version);
    let target_id = event.target_id.map(|value| value.to_string());
    let session_id = event.session_id.map(|value| value.to_string());
    let aggregate_id = event.aggregate_id.map(|value| value.to_string());
    let op_index = event.op_index.map(i64::from);
    let ref_resolution = event.ref_resolution.map(|value| value.name());

    let event_sql = format!(
        "INSERT INTO {events} \
           (id, namespace, verb, substrate, actor, kind, outcome, payload, \
            payload_schema_version, profile_state_version, duration_us, target_id, \
            session_id, aggregate_kind, aggregate_id, created_at, op_index, ref_resolution) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, $18)",
        events = PostgresStores::table_for(quoted_schema, "events")
    );
    tx.query_typed(
        &event_sql,
        &[
            (&id, Type::TEXT),
            (&event.namespace, Type::TEXT),
            (&event.verb, Type::TEXT),
            (&substrate, Type::TEXT),
            (&event.actor, Type::TEXT),
            (&kind, Type::TEXT),
            (&outcome, Type::TEXT),
            (&payload, Type::TEXT),
            (&payload_schema_version, Type::INT8),
            (&profile_state_version, Type::INT8),
            (&event.duration_us, Type::INT8),
            (&target_id, Type::TEXT),
            (&session_id, Type::TEXT),
            (&event.aggregate_kind, Type::TEXT),
            (&aggregate_id, Type::TEXT),
            (&event.created_at, Type::INT8),
            (&op_index, Type::INT8),
            (&ref_resolution, Type::TEXT),
        ],
    )
    .await
    .map_err(failed(operation))?;

    let obs_sql = format!(
        "INSERT INTO {observations} \
           (event_id, entity_id, referent_kind, role, position) \
         VALUES ($1, $2, $3, $4, $5)",
        observations = PostgresStores::table_for(quoted_schema, "event_observations")
    );
    for observation in observations {
        let obs_event_id = observation.event_id.to_string();
        let obs_entity_id = observation.entity_id.to_string();
        let referent_kind = observation.referent_kind.name();
        let role = observation.role.name();
        let position = i64::from(observation.position);
        tx.query_typed(
            &obs_sql,
            &[
                (&obs_event_id, Type::TEXT),
                (&obs_entity_id, Type::TEXT),
                (&referent_kind, Type::TEXT),
                (&role, Type::TEXT),
                (&position, Type::INT8),
            ],
        )
        .await
        .map_err(failed(operation))?;
    }
    Ok(())
}

async fn append_events_in_tx(
    tx: &mut PgTx<'_>,
    quoted_schema: &str,
    events: &[Event],
) -> StorageResult<BatchWriteSummary> {
    const OP: &str = "append_events";
    let attempted = events.len() as u64;
    let mut affected = 0u64;
    for event in events {
        execute_event_insert(tx, quoted_schema, OP, event).await?;
        affected += 1;
    }
    Ok(BatchWriteSummary {
        attempted,
        affected,
        ..BatchWriteSummary::default()
    })
}

#[async_trait]
impl EventStore for PostgresStores {
    async fn append_event(&self, event: Event) -> StorageResult<()> {
        const OP: &str = "append_event";
        let result = async {
            let mut store = self.store_for_write(OP).await?;
            let transaction = store.begin_write_transaction(OP).await?;
            let mut tx = PgTx::new(transaction.client());
            execute_event_insert(&mut tx, self.quoted_schema(), OP, &event).await?;
            transaction.commit().await.map_err(failed(OP))?;
            Ok(())
        }
        .await;
        khive_storage::usage::account_event_write(result.as_ref().map(|()| 1));
        result
    }

    async fn append_events(&self, events: Vec<Event>) -> StorageResult<BatchWriteSummary> {
        const OP: &str = "append_events";
        let result = async {
            let mut store = self.store_for_write(OP).await?;
            let transaction = store.begin_write_transaction(OP).await?;
            let mut tx = PgTx::new(transaction.client());
            let summary = append_events_in_tx(&mut tx, self.quoted_schema(), &events).await?;
            transaction.commit().await.map_err(failed(OP))?;
            Ok(summary)
        }
        .await;
        khive_storage::usage::account_event_write(result.as_ref().map(|summary| summary.affected));
        result
    }

    async fn get_event(&self, _id: Uuid) -> StorageResult<Option<Event>> {
        Err(unserved(CAPABILITY, "get_event"))
    }

    async fn query_events(
        &self,
        _filter: EventFilter,
        _page: PageRequest,
    ) -> StorageResult<Page<Event>> {
        Err(unserved(CAPABILITY, "query_events"))
    }

    async fn count_events(&self, _filter: EventFilter) -> StorageResult<u64> {
        Err(unserved(CAPABILITY, "count_events"))
    }
}

#[async_trait]
impl EventStore for PgWriteUnit<'_> {
    async fn append_event(&self, event: Event) -> StorageResult<()> {
        const OP: &str = "append_event";
        let result = async {
            let mut guard = self.lock_tx().await;
            let mut tx = guard.tx(OP)?;
            execute_event_insert(&mut tx, self.quoted_schema(), OP, &event).await
        }
        .await;
        khive_storage::usage::account_event_write(result.as_ref().map(|()| 1));
        result
    }

    async fn append_events(&self, events: Vec<Event>) -> StorageResult<BatchWriteSummary> {
        const OP: &str = "append_events";
        let result = async {
            let mut guard = self.lock_tx().await;
            let mut tx = guard.tx(OP)?;
            append_events_in_tx(&mut tx, self.quoted_schema(), &events).await
        }
        .await;
        khive_storage::usage::account_event_write(result.as_ref().map(|summary| summary.affected));
        result
    }

    async fn get_event(&self, _id: Uuid) -> StorageResult<Option<Event>> {
        Err(unserved(CAPABILITY, "get_event"))
    }

    async fn query_events(
        &self,
        _filter: EventFilter,
        _page: PageRequest,
    ) -> StorageResult<Page<Event>> {
        Err(unserved(CAPABILITY, "query_events"))
    }

    async fn count_events(&self, _filter: EventFilter) -> StorageResult<u64> {
        Err(unserved(CAPABILITY, "count_events"))
    }
}
