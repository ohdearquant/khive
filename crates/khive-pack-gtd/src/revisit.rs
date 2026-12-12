use chrono::{DateTime, Datelike, FixedOffset, SecondsFormat, Utc};
use khive_runtime::gtd_audit::{
    gtd_writer_failure, note_gtd_no_change, prepare_gtd_write, GtdNoChange, GtdWrite,
};
use khive_runtime::{deser_params, NamespaceToken, RuntimeError};
use khive_storage::note::{FilterOp, Note, PropertyFilter};
use khive_storage::{AtomicUnitOp, SqlDialect, SqlStatement, SqlValue, SqlWriter, StorageResult};
use serde::{Deserialize, Deserializer};
use serde_json::{json, Map, Value};

use crate::handlers::{
    gtd_noop_assertion_statement_for_dialect, gtd_transition_statement_for_dialect, load_task,
    next_lifecycle_updated_at, short_id,
};
use crate::queries::adapt_prepared_gtd_event;
use crate::schema::normalize_status;
use crate::GtdPack;

pub(crate) const PARKED_STATUSES: [&str; 2] = ["waiting", "someday"];
pub(crate) const PROPERTY: &str = "revisit_at";

pub(crate) fn date_filter(op: FilterOp, value: SqlValue) -> PropertyFilter {
    PropertyFilter {
        json_path: "$.revisit_at".into(),
        op,
        value,
    }
}

pub(crate) fn is_parked(status: &str) -> bool {
    PARKED_STATUSES.contains(&status)
}

pub(crate) fn parse_date(raw: &str) -> Result<DateTime<FixedOffset>, RuntimeError> {
    DateTime::parse_from_rfc3339(raw).map_err(|_| {
        RuntimeError::InvalidInput("revisit_at must be a timezone-bearing RFC 3339 instant".into())
    })
}

pub(crate) fn format_date(date: DateTime<FixedOffset>) -> String {
    let utc = date.with_timezone(&Utc);
    // A valid offset at the edge of the four-digit year range can cross it in UTC.
    if (0..=9999).contains(&utc.year()) {
        utc.to_rfc3339_opts(SecondsFormat::AutoSi, true)
    } else {
        date.to_rfc3339_opts(SecondsFormat::AutoSi, true)
    }
}

pub(crate) fn parse_change(value: &Value) -> Result<Option<DateTime<FixedOffset>>, RuntimeError> {
    match value {
        Value::Null => Ok(None),
        Value::String(raw) => parse_date(raw).map(Some),
        _ => Err(RuntimeError::InvalidInput(
            "revisit_at must be a timezone-bearing RFC 3339 instant or null".into(),
        )),
    }
}

pub(crate) fn require_parked(status: &str) -> Result<(), RuntimeError> {
    if is_parked(status) {
        Ok(())
    } else {
        Err(RuntimeError::InvalidInput(
            "revisit_at is only allowed for waiting or someday tasks".into(),
        ))
    }
}

pub(crate) fn set_date(properties: &mut Map<String, Value>, date: Option<DateTime<FixedOffset>>) {
    if let Some(date) = date {
        properties.insert(PROPERTY.to_owned(), json!(format_date(date)));
    } else {
        properties.remove(PROPERTY);
    }
}

pub(crate) fn matches_date(stored: Option<&Value>, date: Option<DateTime<FixedOffset>>) -> bool {
    match (stored, date) {
        (None | Some(Value::Null), None) => true,
        (Some(Value::String(raw)), Some(date)) => {
            DateTime::parse_from_rfc3339(raw).is_ok_and(|stored| stored == date)
        }
        _ => false,
    }
}

pub(crate) fn supplied_date<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Value>, D::Error> {
    Value::deserialize(deserializer).map(Some)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RevisitParams {
    id: String,
    revisit_at: Value,
    expected_status: String,
}

struct PreparedRevisit {
    statement: SqlStatement,
    changed: bool,
}

#[cfg(test)]
tokio::task_local! {
    static REVISIT_PREPARED: std::sync::Arc<tokio::sync::Barrier>;
}

async fn apply_revisit(
    writer: &mut dyn SqlWriter,
    prepared: PreparedRevisit,
) -> StorageResult<bool> {
    if prepared.changed {
        Ok(writer.execute(prepared.statement).await? == 1)
    } else {
        Ok(writer.query_all(prepared.statement).await?.len() == 1)
    }
}

fn prepare_revisit(
    note: &Note,
    expected: &str,
    date: Option<DateTime<FixedOffset>>,
    dialect: SqlDialect,
) -> Result<PreparedRevisit, RuntimeError> {
    let existing = note.properties.as_ref().and_then(|p| p.get(PROPERTY));
    let changed = !matches_date(existing, date);
    let statement = if changed {
        let mut properties = note.properties.clone().unwrap_or_else(|| json!({}));
        let map = properties.as_object_mut().ok_or_else(|| {
            RuntimeError::InvalidInput("task properties must be a JSON object".into())
        })?;
        set_date(map, date);
        let mut statement = gtd_transition_statement_for_dialect(
            note,
            expected,
            expected,
            &properties,
            next_lifecycle_updated_at(note.updated_at)?,
            dialect,
        )?;
        statement.label = Some("gtd_revisit".into());
        statement
    } else {
        gtd_noop_assertion_statement_for_dialect(note, expected, dialect)?
    };
    Ok(PreparedRevisit { statement, changed })
}

impl GtdPack {
    pub(crate) async fn handle_revisit(
        &self,
        token: &NamespaceToken,
        params: Value,
    ) -> Result<Value, RuntimeError> {
        let params: RevisitParams = deser_params(params)?;
        let expected = normalize_status(&params.expected_status);
        if !is_parked(expected) {
            return Err(RuntimeError::InvalidInput(
                "expected_status must be waiting or someday".into(),
            ));
        }
        let date = parse_change(&params.revisit_at)?;
        let (note, current) = load_task(self.runtime(), token, &params.id)
            .await
            .inspect_err(|_| note_gtd_no_change(GtdNoChange::RefusedAfterHandler))?;
        if current != expected {
            return Err(RuntimeError::InvalidInput(format!(
                "revisit: task {} is {current:?}, expected {expected:?}",
                short_id(note.id)
            )));
        }
        let dialect = self.dialect();
        let prepared = prepare_revisit(&note, expected, date, dialect)?;
        #[cfg(test)]
        if let Ok(barrier) = REVISIT_PREPARED.try_with(std::sync::Arc::clone) {
            barrier.wait().await;
        }
        let changed = prepared.changed;
        let mut event = changed
            .then(|| prepare_gtd_write(token, &note.namespace, note.id, GtdWrite::Revisit, None))
            .transpose()?;
        if let Some(event) = event.as_mut() {
            adapt_prepared_gtd_event(event, dialect)?;
        }
        let receipt = event.as_ref().map(|event| event.receipt());
        let op: AtomicUnitOp = Box::new(move |writer| {
            Box::pin(async move {
                let matched = apply_revisit(writer, prepared).await?;
                if let Some(event) = event.filter(|_| matched) {
                    event.append_on_writer(writer).await?;
                }
                Ok(Box::new(matched) as Box<dyn std::any::Any + Send>)
            })
        });
        let result = self
            .sql()
            .atomic_unit(op)
            .await
            .map_err(gtd_writer_failure)?;
        if !*result.downcast::<bool>().expect("revisit guard result") {
            return Err(RuntimeError::InvalidInput(format!(
                "revisit: task {} changed after it was resolved; retry with fresh state",
                short_id(note.id)
            )));
        }
        if let Some(receipt) = receipt {
            receipt.committed();
        } else {
            note_gtd_no_change(GtdNoChange::SameStatusNoop);
        }
        Ok(json!({
            "id": short_id(note.id), "full_id": note.id.to_string(),
            "status": expected, "revisit_at": date.map(format_date), "changed": changed,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use khive_runtime::{KhiveRuntime, Namespace, VerbRegistryBuilder};
    use khive_storage::{EventFilter, PageRequest};

    #[tokio::test]
    async fn revisit_update_binds_snapshot_version_and_refuses_a_version_only_change() {
        let runtime = KhiveRuntime::memory().unwrap();
        let token = runtime.authorize(Namespace::local()).unwrap();
        let pack = GtdPack::new(runtime.clone());
        let task = pack
            .handle_assign(&token, json!({"title":"parked task", "status":"waiting"}))
            .await
            .unwrap();
        let id = task["full_id"].as_str().unwrap();
        let (note, _) = load_task(&runtime, &token, id).await.unwrap();
        let date = Some(parse_date("2026-09-01T00:00:00Z").unwrap());
        let stale = prepare_revisit(&note, "waiting", date, SqlDialect::Sqlite).unwrap();
        assert!(stale.statement.sql.trim_end().ends_with("AND version = ?7"));
        assert!(matches!(
            stale.statement.params.as_slice(),
            [_, _, _, _, _, _, SqlValue::Integer(version)] if *version == note.version
        ));
        {
            let mut writer = runtime.sql().writer().await.unwrap();
            assert_eq!(
                writer
                    .execute(SqlStatement {
                        sql: "UPDATE notes SET version = version + 1 WHERE id = ?1".into(),
                        params: vec![SqlValue::Text(id.into())],
                        label: None,
                    })
                    .await
                    .unwrap(),
                1
            );
            assert!(!apply_revisit(&mut *writer, stale).await.unwrap());
        }
        let (new_snapshot, status) = load_task(&runtime, &token, id).await.unwrap();
        assert_eq!(new_snapshot.updated_at, note.updated_at);
        assert_eq!(new_snapshot.version, note.version + 1);
        assert!(new_snapshot
            .properties
            .as_ref()
            .unwrap()
            .get(PROPERTY)
            .is_none());
        let fresh = prepare_revisit(&new_snapshot, &status, date, SqlDialect::Sqlite).unwrap();
        let mut writer = runtime.sql().writer().await.unwrap();
        assert!(apply_revisit(&mut *writer, fresh).await.unwrap());
    }

    #[tokio::test]
    async fn the_losing_revisit_records_a_refusal_and_no_lifecycle_event() {
        let runtime = KhiveRuntime::memory().unwrap();
        let mut registry = VerbRegistryBuilder::new();
        registry.register(khive_pack_kg::KgPack::new(runtime.clone()));
        registry.register(GtdPack::new(runtime.clone()));
        registry.with_default_namespace("local");
        registry.with_actor_id(Some("revisit-race".into()));
        registry.with_runtime_event_store(&runtime).unwrap();
        let registry = registry.build().unwrap();
        let task = registry
            .dispatch(
                "gtd.assign",
                json!({"title":"parked task", "status":"waiting"}),
            )
            .await
            .unwrap();
        let id = task["full_id"].as_str().unwrap();
        let call = |date| {
            registry.dispatch(
                "gtd.revisit",
                json!({"id":id, "expected_status":"waiting", "revisit_at":date}),
            )
        };
        // Both real dispatches must read the original version before either
        // is allowed to queue its write.
        let (left, right) = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            REVISIT_PREPARED.scope(std::sync::Arc::new(tokio::sync::Barrier::new(2)), async {
                tokio::join!(call("2026-09-01T00:00:00Z"), call("2026-09-02T00:00:00Z"))
            }),
        )
        .await
        .expect("both dispatches prepare and settle");
        let (winner, refusal) = match (left, right) {
            (Ok(winner), Err(refusal)) | (Err(refusal), Ok(winner)) => (winner, refusal),
            pair => panic!("expected one commit and one refusal, got {pair:?}"),
        };
        assert_eq!(winner["changed"], true);
        assert!(refusal
            .to_string()
            .contains("changed after it was resolved"));

        let token = runtime.authorize(Namespace::local()).unwrap();
        let (note, _) = load_task(&runtime, &token, id).await.unwrap();
        assert_eq!(note.properties.unwrap()[PROPERTY], winner[PROPERTY]);
        let events = runtime
            .backend()
            .events_for_namespace("local")
            .unwrap()
            .query_events(
                EventFilter::default(),
                PageRequest {
                    limit: 50,
                    offset: 0,
                },
            )
            .await
            .unwrap()
            .items;
        let committed: Vec<_> = events
            .iter()
            .filter(|event| event.payload["gtd_write"]["kind"] == "revisit")
            .collect();
        assert_eq!(committed.len(), 1);
        assert_eq!(committed[0].target_id, Some(note.id));
        let diagnostics: Vec<_> = events
            .iter()
            .filter(|event| event.verb == "gtd.revisit")
            .filter_map(|event| event.payload.get("gtd_write_diagnostic"))
            .collect();
        assert_eq!(diagnostics.len(), 2);
        assert!(diagnostics.contains(&&json!({"kind":"linked", "event_ids":[committed[0].id]})));
        assert!(diagnostics.contains(&&json!({
            "kind":"no_lifecycle_change",
            "reason":"refused_after_handler"
        })));
    }

    #[tokio::test]
    async fn an_intervening_transition_invalidates_revisit_writes_and_equal_date_assertions() {
        let runtime = KhiveRuntime::memory().unwrap();
        let token = runtime.authorize(Namespace::local()).unwrap();
        let pack = GtdPack::new(runtime.clone());
        let raw_date = "2026-08-09T04:05:06Z";
        let task = pack
            .handle_assign(
                &token,
                json!({
                    "title":"parked task", "status":"waiting", "revisit_at":raw_date
                }),
            )
            .await
            .unwrap();
        let id = task["full_id"].as_str().unwrap();
        let (note, _) = load_task(&runtime, &token, id).await.unwrap();
        let set = prepare_revisit(
            &note,
            "waiting",
            Some(parse_date("2026-09-01T00:00:00Z").unwrap()),
            SqlDialect::Sqlite,
        )
        .unwrap();
        let noop = prepare_revisit(
            &note,
            "waiting",
            Some(parse_date(raw_date).unwrap()),
            SqlDialect::Sqlite,
        )
        .unwrap();
        assert!(set.changed);
        assert!(!noop.changed);

        pack.handle_transition(&token, json!({"id":id,"status":"active"}))
            .await
            .unwrap();
        {
            let mut writer = runtime.sql().writer().await.unwrap();
            assert!(!apply_revisit(&mut *writer, set).await.unwrap());
            assert!(!apply_revisit(&mut *writer, noop).await.unwrap());
        }
        let (after, status) = load_task(&runtime, &token, id).await.unwrap();
        assert_eq!(status, "active");
        assert!(after.properties.unwrap().get(PROPERTY).is_none());
    }
}
