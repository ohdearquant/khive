//! [`EventStore`] on Postgres. Appends, reads, pages and counts are served on the pooled handle;
//! reads inside a write unit refuse by name until the change that serves them.

use std::collections::BTreeMap;

use async_trait::async_trait;
use khive_storage::event::{
    EventGroupBy, EventOrderKey, EventPageQuery, EventPageRow, EventPageWindow,
};
use khive_storage::{
    BatchWriteSummary, Event, EventFilter, EventObservation, EventOutcome, EventStore,
    ObservationRole, Page, PageRequest, ReferentKind, SqlValue, StorageCapability, StorageError,
    StorageResult, SubstrateKind,
};
use khive_types::{EventKind, Id128, RefResolution};
use tokio_postgres::types::{ToSql, Type};
use tokio_postgres::Row;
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

    async fn get_event(&self, id: Uuid) -> StorageResult<Option<Event>> {
        self.event_by_id("get_event", id).await
    }

    async fn query_events(
        &self,
        filter: EventFilter,
        page: PageRequest,
    ) -> StorageResult<Page<Event>> {
        self.query_events_in_namespace(DEFAULT_NAMESPACE, filter, page)
            .await
    }

    async fn query_event_page(&self, query: EventPageQuery) -> StorageResult<EventPageWindow> {
        self.query_event_page_in_namespace(DEFAULT_NAMESPACE, query)
            .await
    }

    async fn count_events(&self, filter: EventFilter) -> StorageResult<u64> {
        self.count_events_in_namespace(DEFAULT_NAMESPACE, filter)
            .await
    }

    async fn count_events_grouped(
        &self,
        filter: EventFilter,
        group_by: EventGroupBy,
    ) -> StorageResult<BTreeMap<String, u64>> {
        self.count_events_grouped_in_namespace(DEFAULT_NAMESPACE, filter, group_by)
            .await
    }
}

const DEFAULT_NAMESPACE: &str = "local";
const MAX_EVENT_PAGE_ROWS: u32 = 4096;
const MAX_EVENT_PAGE_RAW_TEXT_BYTES: usize = 1024 * 1024;
const MAX_EXCLUDE_NAMESPACES: usize = 32;
const PAGE_OPERATION: &str = "query_event_page";

/// The columns an event read selects from the events table under the alias `e`, in the order
/// [`read_event`] takes them.
const EVENT_COLUMNS: &str =
    "e.id, e.namespace, e.verb, e.substrate, e.actor, e.kind, e.outcome, e.payload, \
     e.payload_schema_version, e.profile_state_version, e.duration_us, e.target_id, \
     e.session_id, e.aggregate_kind, e.aggregate_id, e.created_at, e.op_index, e.ref_resolution";

impl PostgresStores {
    /// The event `id` names, regardless of namespace.
    async fn event_by_id(&self, operation: &'static str, id: Uuid) -> StorageResult<Option<Event>> {
        let sql = format!(
            "SELECT {EVENT_COLUMNS} FROM {} e WHERE e.id = $1",
            self.table("events")
        );
        let id = id.to_string();
        let mut store = self.store().await?;
        let transaction = store.begin_read_transaction().await?;
        let rows = transaction
            .query_typed(&sql, &[(&id, Type::TEXT)])
            .await
            .map_err(failed(operation))?;
        let event = rows
            .first()
            .map(|row| read_event(row, operation))
            .transpose()?;
        transaction.commit().await.map_err(failed(operation))?;
        Ok(event)
    }

    async fn query_events_in_namespace(
        &self,
        namespace: &str,
        filter: EventFilter,
        page: PageRequest,
    ) -> StorageResult<Page<Event>> {
        const OPERATION: &str = "query_events";
        validate_json_equality_paths(&filter.payload_equalities, OPERATION)?;
        let limit_i64 = i64::from(page.limit);
        let offset_i64 = i64::try_from(page.offset).map_err(|_| {
            invalid_input(
                OPERATION,
                format!(
                    "PageRequest: offset must be <= i64::MAX, got {}",
                    page.offset
                ),
            )
        })?;

        let (where_clause, mut params) =
            build_event_filter_sql(&self.table("event_observations"), namespace, &filter);
        params.push(Param::int8(limit_i64));
        let limit_idx = params.len();
        params.push(Param::int8(offset_i64));
        let offset_idx = params.len();

        let sql = format!(
            "SELECT {EVENT_COLUMNS} FROM {} e{where_clause} \
             ORDER BY e.created_at DESC, e.id COLLATE \"C\" DESC \
             LIMIT ${limit_idx} OFFSET ${offset_idx}",
            self.table("events")
        );
        let typed = as_typed_params(&params);
        let mut store = self.store().await?;
        let transaction = store.begin_read_transaction().await?;
        let rows = transaction
            .query_typed(&sql, &typed)
            .await
            .map_err(failed(OPERATION))?;
        let mut items = Vec::with_capacity(rows.len());
        for row in &rows {
            items.push(read_event(row, OPERATION)?);
        }
        transaction.commit().await.map_err(failed(OPERATION))?;
        Ok(Page { items, total: None })
    }

    async fn query_event_page_in_namespace(
        &self,
        namespace: &str,
        query: EventPageQuery,
    ) -> StorageResult<EventPageWindow> {
        validate_page_query(&query)?;

        let mut conditions = Vec::new();
        let mut params = Vec::new();

        params.push(Param::text(namespace));
        conditions.push(format!("e.namespace = ${}", params.len()));
        params.push(Param::int8(query.since_us));
        conditions.push(format!("e.created_at >= ${}", params.len()));
        params.push(Param::int8(query.until_us));
        conditions.push(format!("e.created_at < ${}", params.len()));

        if !query.kinds.is_empty() {
            let kinds: Vec<String> = query.kinds.iter().map(|k| k.name().to_owned()).collect();
            params.push(Param::text_array(kinds));
            conditions.push(format!("e.kind = ANY(${})", params.len()));
        }
        if !query.actors.is_empty() {
            params.push(Param::text_array(query.actors.clone()));
            conditions.push(format!("e.actor = ANY(${})", params.len()));
        }
        if !query.exclude_namespaces.is_empty() {
            params.push(Param::text_array(query.exclude_namespaces.clone()));
            conditions.push(format!("NOT (e.namespace = ANY(${}))", params.len()));
        }
        if let Some(after) = &query.after {
            params.push(Param::int8(after.created_at_us));
            let ts_idx = params.len();
            params.push(Param::text(after.physical_id.as_str()));
            let id_idx = params.len();
            conditions.push(format!(
                "(e.created_at, e.id COLLATE \"C\") > (${ts_idx}, ${id_idx} COLLATE \"C\")"
            ));
        }

        params.push(Param::int8(i64::from(query.max_rows)));
        let limit_idx = params.len();

        let sql = format!(
            "SELECT {EVENT_COLUMNS} FROM {} e WHERE {} \
             ORDER BY e.created_at ASC, e.id COLLATE \"C\" ASC \
             LIMIT ${limit_idx}",
            self.table("events"),
            conditions.join(" AND ")
        );
        let typed = as_typed_params(&params);
        let mut store = self.store().await?;
        let transaction = store.begin_read_transaction().await?;
        let rows = transaction
            .query_typed(&sql, &typed)
            .await
            .map_err(failed(PAGE_OPERATION))?;
        transaction.commit().await.map_err(failed(PAGE_OPERATION))?;

        let mut result = Vec::new();
        let mut raw_bytes = 0usize;
        let mut budget_stop = None;
        let get = failed(PAGE_OPERATION);
        for row in &rows {
            let row_bytes = event_row_raw_text_bytes(row, PAGE_OPERATION)?;
            if raw_bytes.saturating_add(row_bytes) > MAX_EVENT_PAGE_RAW_TEXT_BYTES {
                let physical_id: String = row.try_get(0).map_err(&get)?;
                physical_uuid(&physical_id).ok_or_else(|| {
                    invalid_input(PAGE_OPERATION, "invalid stored event page ordering key")
                })?;
                let created_at_us: i64 = row.try_get(15).map_err(&get)?;
                budget_stop = Some(EventOrderKey {
                    created_at_us,
                    physical_id,
                });
                break;
            }
            raw_bytes += row_bytes;
            let physical_id: String = row.try_get(0).map_err(&get)?;
            let id = physical_uuid(&physical_id).ok_or_else(|| {
                invalid_input(PAGE_OPERATION, "invalid stored event page ordering key")
            })?;
            let created_at_us: i64 = row.try_get(15).map_err(&get)?;
            let event = read_event(row, PAGE_OPERATION)?;
            if event.id != id || event.created_at != created_at_us {
                return Err(invalid_input(
                    PAGE_OPERATION,
                    "event page row does not match its stored ordering key",
                ));
            }
            result.push(EventPageRow {
                order_key: EventOrderKey {
                    created_at_us,
                    physical_id,
                },
                event,
            });
        }

        Ok(EventPageWindow {
            rows: result,
            budget_stop,
        })
    }

    async fn count_events_in_namespace(
        &self,
        namespace: &str,
        filter: EventFilter,
    ) -> StorageResult<u64> {
        const OPERATION: &str = "count_events";
        validate_json_equality_paths(&filter.payload_equalities, OPERATION)?;
        let (where_clause, params) =
            build_event_filter_sql(&self.table("event_observations"), namespace, &filter);
        let sql = format!(
            "SELECT COUNT(*) FROM {} e{where_clause}",
            self.table("events")
        );
        let typed = as_typed_params(&params);
        let mut store = self.store().await?;
        let transaction = store.begin_read_transaction().await?;
        let rows = transaction
            .query_typed(&sql, &typed)
            .await
            .map_err(failed(OPERATION))?;
        let count: i64 = rows
            .first()
            .ok_or_else(|| undecodable(OPERATION, "count", "missing count row"))?
            .try_get(0)
            .map_err(failed(OPERATION))?;
        let count = parse_u64_column(OPERATION, "count", count)?;
        transaction.commit().await.map_err(failed(OPERATION))?;
        Ok(count)
    }

    async fn count_events_grouped_in_namespace(
        &self,
        namespace: &str,
        filter: EventFilter,
        group_by: EventGroupBy,
    ) -> StorageResult<BTreeMap<String, u64>> {
        const OPERATION: &str = "count_events_grouped";
        validate_json_equality_paths(&filter.payload_equalities, OPERATION)?;
        let (where_clause, params) =
            build_event_filter_sql(&self.table("event_observations"), namespace, &filter);
        let column = group_by.column();
        let sql = format!(
            "SELECT e.{column}, COUNT(*) FROM {} e{where_clause} GROUP BY e.{column}",
            self.table("events")
        );
        let typed = as_typed_params(&params);
        let mut store = self.store().await?;
        let transaction = store.begin_read_transaction().await?;
        let rows = transaction
            .query_typed(&sql, &typed)
            .await
            .map_err(failed(OPERATION))?;
        let mut counts = BTreeMap::new();
        let get = failed(OPERATION);
        for row in &rows {
            let key: String = row.try_get(0).map_err(&get)?;
            let count: i64 = row.try_get(1).map_err(&get)?;
            counts.insert(key, parse_u64_column(OPERATION, "count", count)?);
        }
        transaction.commit().await.map_err(failed(OPERATION))?;
        Ok(counts)
    }
}

fn undecodable(
    operation: &'static str,
    column: &str,
    error: impl std::fmt::Display,
) -> StorageError {
    StorageError::driver(
        CAPABILITY,
        operation,
        std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("events.{column}: {error}"),
        ),
    )
}

fn parse_uuid(operation: &'static str, column: &str, text: &str) -> StorageResult<Uuid> {
    Uuid::parse_str(text).map_err(|error| undecodable(operation, column, error))
}

fn parse_u32_column(operation: &'static str, column: &str, value: i64) -> StorageResult<u32> {
    u32::try_from(value)
        .map_err(|_| undecodable(operation, column, format!("{value} out of u32 range")))
}

fn parse_u64_column(operation: &'static str, column: &str, value: i64) -> StorageResult<u64> {
    u64::try_from(value)
        .map_err(|_| undecodable(operation, column, format!("{value} out of u64 range")))
}

fn outcome_from_str(operation: &'static str, text: &str) -> StorageResult<EventOutcome> {
    match text {
        "success" => Ok(EventOutcome::Success),
        "denied" => Ok(EventOutcome::Denied),
        "error" => Ok(EventOutcome::Error),
        other => Err(undecodable(
            operation,
            "outcome",
            format!("unknown EventOutcome: {other}"),
        )),
    }
}

fn physical_uuid(id: &str) -> Option<Uuid> {
    if !matches!(id.len(), 32 | 36 | 38 | 45) {
        return None;
    }
    Uuid::parse_str(id).ok()
}

/// Sum the UTF-8 byte lengths of all non-null text columns in an [`EVENT_COLUMNS`] row.
fn event_row_raw_text_bytes(row: &Row, operation: &'static str) -> StorageResult<usize> {
    let get = failed(operation);
    let mut total = 0usize;
    for column in [0, 1, 2, 3, 4, 5, 6, 7] {
        let value: &str = row.try_get(column).map_err(&get)?;
        total = total.saturating_add(value.len());
    }
    for column in [11, 12, 13, 14, 17] {
        if let Some(value) = row.try_get::<_, Option<&str>>(column).map_err(&get)? {
            total = total.saturating_add(value.len());
        }
    }
    Ok(total)
}

/// One event from a row of [`EVENT_COLUMNS`].
fn read_event(row: &Row, operation: &'static str) -> StorageResult<Event> {
    let get = failed(operation);
    let id_str: String = row.try_get(0).map_err(&get)?;
    let namespace: String = row.try_get(1).map_err(&get)?;
    let verb: String = row.try_get(2).map_err(&get)?;
    let substrate_str: String = row.try_get(3).map_err(&get)?;
    let actor: String = row.try_get(4).map_err(&get)?;
    let kind_str: String = row.try_get(5).map_err(&get)?;
    let outcome_str: String = row.try_get(6).map_err(&get)?;
    let payload_str: String = row.try_get(7).map_err(&get)?;
    let payload_schema_version: i64 = row.try_get(8).map_err(&get)?;
    let profile_state_version: Option<i64> = row.try_get(9).map_err(&get)?;
    let duration_us: i64 = row.try_get(10).map_err(&get)?;
    let target_str: Option<String> = row.try_get(11).map_err(&get)?;
    let session_str: Option<String> = row.try_get(12).map_err(&get)?;
    let aggregate_kind: Option<String> = row.try_get(13).map_err(&get)?;
    let aggregate_str: Option<String> = row.try_get(14).map_err(&get)?;
    let created_at: i64 = row.try_get(15).map_err(&get)?;
    let op_index = row
        .try_get::<_, Option<i64>>(16)
        .map_err(&get)?
        .map(|value| parse_u32_column(operation, "op_index", value))
        .transpose()?;
    let ref_resolution = row
        .try_get::<_, Option<String>>(17)
        .map_err(&get)?
        .map(|value| {
            value
                .parse::<RefResolution>()
                .map_err(|error| undecodable(operation, "ref_resolution", error))
        })
        .transpose()?;
    if op_index.is_some() != ref_resolution.is_some() {
        return Err(undecodable(
            operation,
            "op_index",
            "event operation attribution must be present or absent together",
        ));
    }

    let id = parse_uuid(operation, "id", &id_str)?;
    let substrate = substrate_str.parse::<SubstrateKind>().map_err(|_| {
        undecodable(
            operation,
            "substrate",
            format!("unknown SubstrateKind: {substrate_str}"),
        )
    })?;
    let kind = kind_str
        .parse::<EventKind>()
        .map_err(|_| undecodable(operation, "kind", format!("unknown EventKind: {kind_str}")))?;
    let outcome = outcome_from_str(operation, &outcome_str)?;
    let payload: serde_json::Value = serde_json::from_str(&payload_str)
        .map_err(|error| undecodable(operation, "payload", error))?;
    let target_id = target_str
        .as_deref()
        .map(|text| parse_uuid(operation, "target_id", text))
        .transpose()?;
    let session_id = session_str
        .as_deref()
        .map(|text| parse_uuid(operation, "session_id", text))
        .transpose()?;
    let aggregate_id = aggregate_str
        .as_deref()
        .map(|text| parse_uuid(operation, "aggregate_id", text))
        .transpose()?;
    let payload_schema_version =
        parse_u32_column(operation, "payload_schema_version", payload_schema_version)?;
    let profile_state_version = profile_state_version
        .map(|value| parse_u64_column(operation, "profile_state_version", value))
        .transpose()?;

    Ok(Event {
        id,
        namespace,
        verb,
        substrate,
        actor,
        kind,
        outcome,
        payload,
        payload_schema_version,
        profile_state_version,
        duration_us,
        target_id,
        session_id,
        aggregate_kind,
        aggregate_id,
        created_at,
        op_index,
        ref_resolution,
    })
}

fn is_valid_json_path(path: &str) -> bool {
    path.starts_with("$.")
        && path[2..].split('.').all(|part| {
            !part.is_empty() && part.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        })
}

fn validate_json_equality_paths(
    predicates: &[(String, SqlValue)],
    operation: &'static str,
) -> StorageResult<()> {
    for (path, _) in predicates {
        if !is_valid_json_path(path) {
            return Err(invalid_input(
                operation,
                format!("invalid JSON equality path: {path:?}"),
            ));
        }
    }
    Ok(())
}

fn validate_page_query(query: &EventPageQuery) -> StorageResult<()> {
    if !(1..=MAX_EVENT_PAGE_ROWS).contains(&query.max_rows) {
        return Err(invalid_input(
            PAGE_OPERATION,
            "event page max_rows must be in 1..=4096",
        ));
    }
    if query.since_us >= query.until_us {
        return Err(invalid_input(
            PAGE_OPERATION,
            "event page requires since_us < until_us",
        ));
    }
    if query.exclude_namespaces.len() > MAX_EXCLUDE_NAMESPACES {
        return Err(invalid_input(
            PAGE_OPERATION,
            "event page permits at most 32 namespace exclusions",
        ));
    }
    if query.after.as_ref().is_some_and(|after| {
        after.created_at_us < query.since_us
            || after.created_at_us >= query.until_us
            || physical_uuid(&after.physical_id).is_none()
    }) {
        return Err(invalid_input(
            PAGE_OPERATION,
            "invalid event page ordering key",
        ));
    }
    Ok(())
}

struct Param {
    value: Box<dyn ToSql + Sync + Send>,
    ty: Type,
}

impl Param {
    fn text(value: impl Into<String>) -> Self {
        Self {
            value: Box::new(value.into()),
            ty: Type::TEXT,
        }
    }

    fn text_array(value: Vec<String>) -> Self {
        Self {
            value: Box::new(value),
            ty: Type::TEXT_ARRAY,
        }
    }

    fn int8(value: i64) -> Self {
        Self {
            value: Box::new(value),
            ty: Type::INT8,
        }
    }

    fn float8(value: f64) -> Self {
        Self {
            value: Box::new(value),
            ty: Type::FLOAT8,
        }
    }
}

fn as_typed_params(params: &[Param]) -> Vec<(&(dyn ToSql + Sync), Type)> {
    params
        .iter()
        .map(|param| {
            (
                param.value.as_ref() as &(dyn ToSql + Sync),
                param.ty.clone(),
            )
        })
        .collect()
}

fn build_event_filter_sql(
    observations_table: &str,
    namespace: &str,
    filter: &EventFilter,
) -> (String, Vec<Param>) {
    let mut conditions = Vec::new();
    let mut params = Vec::new();

    params.push(Param::text(namespace));
    conditions.push(format!("e.namespace = ${}", params.len()));

    if !filter.ids.is_empty() {
        let ids: Vec<String> = filter.ids.iter().map(Uuid::to_string).collect();
        params.push(Param::text_array(ids));
        conditions.push(format!("e.id = ANY(${})", params.len()));
    }
    if !filter.kinds.is_empty() {
        let kinds: Vec<String> = filter.kinds.iter().map(|k| k.name().to_owned()).collect();
        params.push(Param::text_array(kinds));
        conditions.push(format!("e.kind = ANY(${})", params.len()));
    }
    if !filter.verbs.is_empty() {
        params.push(Param::text_array(filter.verbs.clone()));
        conditions.push(format!("e.verb = ANY(${})", params.len()));
    }
    if !filter.substrates.is_empty() {
        let substrates: Vec<String> = filter
            .substrates
            .iter()
            .map(|s| s.name().to_owned())
            .collect();
        params.push(Param::text_array(substrates));
        conditions.push(format!("e.substrate = ANY(${})", params.len()));
    }
    if !filter.actors.is_empty() {
        params.push(Param::text_array(filter.actors.clone()));
        conditions.push(format!("e.actor = ANY(${})", params.len()));
    }
    if let Some(outcome) = filter.outcome {
        params.push(Param::text(outcome.name()));
        conditions.push(format!("e.outcome = ${}", params.len()));
    }

    append_payload_equalities(&mut conditions, &mut params, &filter.payload_equalities);

    if let Some(after) = filter.after {
        params.push(Param::int8(after));
        conditions.push(format!("e.created_at > ${}", params.len()));
    }
    if let Some(before) = filter.before {
        params.push(Param::int8(before));
        conditions.push(format!("e.created_at < ${}", params.len()));
    }
    if let Some(target_id) = filter.target_id {
        params.push(Param::text(target_id.to_string()));
        conditions.push(format!("e.target_id = ${}", params.len()));
    }
    if let Some(session_id) = filter.session_id {
        params.push(Param::text(session_id.to_string()));
        conditions.push(format!("e.session_id = ${}", params.len()));
    }

    push_observation_exists(
        &mut conditions,
        &mut params,
        observations_table,
        None,
        &filter.observed,
    );
    push_observation_exists(
        &mut conditions,
        &mut params,
        observations_table,
        Some("selected"),
        &filter.selected,
    );

    if let Some(proposal_id) = filter.payload_proposal_id {
        params.push(Param::text("proposal_id"));
        let key_idx = params.len();
        params.push(Param::text(proposal_id.to_string()));
        let val_idx = params.len();
        conditions.push(format!(
            "(json_typeof(e.payload::json -> ${key_idx}) = 'string' \
             AND (e.payload::json ->> ${key_idx}) COLLATE \"C\" = ${val_idx})"
        ));
    }

    (format!(" WHERE {}", conditions.join(" AND ")), params)
}

fn push_observation_exists(
    conditions: &mut Vec<String>,
    params: &mut Vec<Param>,
    observations_table: &str,
    role: Option<&'static str>,
    entity_ids: &[Uuid],
) {
    if entity_ids.is_empty() {
        return;
    }
    let ids: Vec<String> = entity_ids.iter().map(Uuid::to_string).collect();
    params.push(Param::text_array(ids));
    let ids_idx = params.len();
    let role_clause = role
        .map(|role| format!(" AND o.role = '{role}'"))
        .unwrap_or_default();
    conditions.push(format!(
        "EXISTS (SELECT 1 FROM {observations_table} o \
         WHERE o.event_id = e.id{role_clause} AND o.entity_id = ANY(${ids_idx}))"
    ));
}

/// Navigate `e.payload::json` along validated object field segments, returning `(json_expr, text_expr)`.
///
/// Chaining `-> $k` on text parameters looks up object keys only and yields SQL `NULL` on arrays
/// or scalars, matching SQLite's `json_extract(payload, '$.a.b')` dot traversal.
fn append_json_path_expr(path: &str, params: &mut Vec<Param>) -> (String, String) {
    let segments: Vec<&str> = path[2..].split('.').collect();
    let mut indices = Vec::with_capacity(segments.len());
    for segment in segments {
        params.push(Param::text(segment));
        indices.push(params.len());
    }
    let mut json_expr = String::from("e.payload::json");
    let mut text_expr = String::from("e.payload::json");
    let last = indices.len() - 1;
    for (pos, idx) in indices.into_iter().enumerate() {
        json_expr.push_str(&format!(" -> ${idx}"));
        if pos == last {
            text_expr.push_str(&format!(" ->> ${idx}"));
        } else {
            text_expr.push_str(&format!(" -> ${idx}"));
        }
    }
    (json_expr, text_expr)
}

fn append_payload_equalities(
    conditions: &mut Vec<String>,
    params: &mut Vec<Param>,
    predicates: &[(String, SqlValue)],
) {
    for (path, value) in predicates {
        match value {
            SqlValue::Null | SqlValue::Blob(_) => {
                conditions.push("FALSE".to_owned());
            }
            SqlValue::Bool(flag) => {
                let (json_expr, text_expr) = append_json_path_expr(path, params);
                params.push(Param::int8(i64::from(*flag)));
                let val_idx = params.len();
                conditions.push(format!(
                    "(CASE json_typeof({json_expr}) \
                      WHEN 'boolean' THEN (CASE WHEN ({text_expr}) = 'true' THEN 1::bigint ELSE 0::bigint END) = ${val_idx} \
                      WHEN 'number' THEN ({text_expr})::numeric = ${val_idx}::numeric \
                      ELSE FALSE END)"
                ));
            }
            SqlValue::Integer(number) => {
                let (json_expr, text_expr) = append_json_path_expr(path, params);
                params.push(Param::int8(*number));
                let val_idx = params.len();
                conditions.push(format!(
                    "(CASE json_typeof({json_expr}) \
                      WHEN 'boolean' THEN (CASE WHEN ({text_expr}) = 'true' THEN 1::bigint ELSE 0::bigint END) = ${val_idx} \
                      WHEN 'number' THEN ({text_expr})::numeric = ${val_idx}::numeric \
                      ELSE FALSE END)"
                ));
            }
            SqlValue::Timestamp(timestamp) => {
                let (json_expr, text_expr) = append_json_path_expr(path, params);
                params.push(Param::int8(timestamp.timestamp_micros()));
                let val_idx = params.len();
                conditions.push(format!(
                    "(CASE json_typeof({json_expr}) \
                      WHEN 'boolean' THEN (CASE WHEN ({text_expr}) = 'true' THEN 1::bigint ELSE 0::bigint END) = ${val_idx} \
                      WHEN 'number' THEN ({text_expr})::numeric = ${val_idx}::numeric \
                      ELSE FALSE END)"
                ));
            }
            SqlValue::Float(number) if !number.is_finite() => {
                conditions.push("FALSE".to_owned());
            }
            SqlValue::Float(number) => {
                let (json_expr, text_expr) = append_json_path_expr(path, params);
                params.push(Param::float8(*number));
                let val_idx = params.len();
                conditions.push(format!(
                    "(CASE json_typeof({json_expr}) \
                      WHEN 'boolean' THEN (CASE WHEN ({text_expr}) = 'true' THEN 1.0::double precision ELSE 0.0::double precision END) = ${val_idx} \
                      WHEN 'number' THEN ({text_expr})::numeric = ${val_idx}::numeric \
                      ELSE FALSE END)"
                ));
            }
            SqlValue::Text(text) => {
                let (json_expr, text_expr) = append_json_path_expr(path, params);
                params.push(Param::text(text.as_str()));
                let val_idx = params.len();
                conditions.push(format!(
                    "(json_typeof({json_expr}) IN ('string', 'object', 'array') \
                     AND ({text_expr}) COLLATE \"C\" = ${val_idx})"
                ));
            }
            SqlValue::Uuid(id) => {
                let (json_expr, text_expr) = append_json_path_expr(path, params);
                params.push(Param::text(id.to_string()));
                let val_idx = params.len();
                conditions.push(format!(
                    "(json_typeof({json_expr}) IN ('string', 'object', 'array') \
                     AND ({text_expr}) COLLATE \"C\" = ${val_idx})"
                ));
            }
            SqlValue::Json(value) => {
                let (json_expr, text_expr) = append_json_path_expr(path, params);
                params.push(Param::text(value.to_string()));
                let val_idx = params.len();
                conditions.push(format!(
                    "(json_typeof({json_expr}) IN ('string', 'object', 'array') \
                     AND ({text_expr}) COLLATE \"C\" = ${val_idx})"
                ));
            }
        }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn valid_and_invalid_json_paths_match_contract() {
        for valid in ["$.flag", "$.nested.label", "$.a_1.B2.c_3"] {
            assert!(is_valid_json_path(valid), "expected valid path: {valid}");
        }
        for invalid in [
            "",
            "$",
            "$.",
            "flag",
            "$.nested..label",
            "$[0]",
            "$.flag[0]",
            "$.flag' OR 1=1 --",
            "$.é",
        ] {
            assert!(
                !is_valid_json_path(invalid),
                "expected invalid path: {invalid}"
            );
        }
    }

    #[test]
    fn physical_uuid_accepts_all_canonical_and_legacy_spellings() {
        for valid in [
            "AAAAAAAA-0000-0000-0000-000000000001",
            "bbbbbbbb000000000000000000000002",
            "{cccccccc-0000-0000-0000-000000000003}",
            "urn:uuid:dddddddd-0000-0000-0000-000000000004",
            "eeeeeeee-0000-0000-0000-000000000005",
        ] {
            assert!(physical_uuid(valid).is_some(), "expected valid: {valid}");
        }
        for invalid in ["", "short", "not-a-uuid"] {
            assert!(
                physical_uuid(invalid).is_none(),
                "expected invalid: {invalid}"
            );
        }
    }

    #[test]
    fn validate_page_query_rejects_out_of_bounds_inputs() {
        let base = || EventPageQuery {
            since_us: 10,
            until_us: 100,
            kinds: vec![],
            actors: vec![],
            exclude_namespaces: vec![],
            after: None,
            max_rows: 10,
        };
        validate_page_query(&base()).expect("valid base query");

        let mut bad_cases = Vec::new();
        for max_rows in [0, MAX_EVENT_PAGE_ROWS + 1] {
            let mut query = base();
            query.max_rows = max_rows;
            bad_cases.push(query);
        }
        for (since_us, until_us) in [(100, 100), (101, 100)] {
            let mut query = base();
            query.since_us = since_us;
            query.until_us = until_us;
            bad_cases.push(query);
        }
        let mut too_many_exclusions = base();
        too_many_exclusions.exclude_namespaces = vec!["ns".into(); MAX_EXCLUDE_NAMESPACES + 1];
        bad_cases.push(too_many_exclusions);

        for (created_at_us, physical_id) in [
            (9, Uuid::from_u128(1).to_string()),
            (100, Uuid::from_u128(1).to_string()),
            (10, "short".into()),
        ] {
            let mut query = base();
            query.after = Some(EventOrderKey {
                created_at_us,
                physical_id,
            });
            bad_cases.push(query);
        }

        for case in bad_cases {
            let error = validate_page_query(&case).expect_err("expected refusal");
            assert!(matches!(
                error,
                StorageError::InvalidInput {
                    capability: StorageCapability::Events,
                    ..
                }
            ));
        }
    }

    #[test]
    fn numeric_column_parsers_enforce_exact_bounds() {
        assert_eq!(parse_u32_column("get_event", "op_index", 0).unwrap(), 0);
        assert_eq!(
            parse_u32_column("get_event", "op_index", i64::from(u32::MAX)).unwrap(),
            u32::MAX
        );
        assert!(parse_u32_column("get_event", "op_index", -1).is_err());
        assert!(parse_u32_column("get_event", "op_index", i64::from(u32::MAX) + 1).is_err());

        assert_eq!(
            parse_u64_column("get_event", "profile_state_version", i64::MAX).unwrap(),
            i64::MAX as u64
        );
        assert!(parse_u64_column("get_event", "profile_state_version", -1).is_err());
    }
}
