//! `operation.list` and `operation.get` (ADR-222 A15.5, Amendment 24). Both read and write
//! nothing.

use serde_json::json;

use super::traces::{read_voided, Lines, MAX_TRACED_OPERATIONS};
use super::{
    col_bytes, col_i64, col_opt_i64, col_opt_text, col_text, format_time, newest_word_list,
    parse_read_identity, stmt, text, HashMap, NamespaceToken, OperationPack, Params, Payload,
    RuntimeError, SqlRow, SqlValue, Value, VerbRegistry, WordList,
};

/// The most headers one page of `list` holds.
const MAX_PAGE_SIZE: usize = 200;

/// The headers a page holds when `page` gives no size.
const DEFAULT_PAGE_SIZE: usize = 50;

/// Where a page starts: after the operation opened at `opened_us` whose id is `id`, in the
/// order of opened time, then id.
struct After {
    opened_us: i64,
    id: String,
}

/// The `next` of a page that ends at `row`.
fn next_after(row: &SqlRow) -> Result<String, RuntimeError> {
    Ok(format!(
        "{}:{}",
        col_i64(row, "opened_at_us")?,
        col_text(row, "operation_id")?
    ))
}

fn parse_after(raw: &str) -> Option<After> {
    let (opened, id) = raw.split_once(':')?;
    if opened.is_empty() || !opened.bytes().all(|byte| byte.is_ascii_digit()) || id.is_empty() {
        return None;
    }
    Some(After {
        opened_us: opened.parse().ok()?,
        id: id.to_owned(),
    })
}

/// `page`: `{size?, after?}`, the size from 1 to [`MAX_PAGE_SIZE`] (A24.3).
fn read_page(params: &Params) -> Result<(usize, Option<After>), RuntimeError> {
    let Some(page) = params.opt_value("page") else {
        return Ok((DEFAULT_PAGE_SIZE, None));
    };
    let Some(page) = page.as_object() else {
        return Err(params.invalid("page must be an object {size?, after?}"));
    };
    if let Some(name) = page
        .keys()
        .find(|name| !matches!(name.as_str(), "size" | "after"))
    {
        return Err(params.invalid(format!("page: unknown member {name:?}")));
    }
    let size = match page.get("size") {
        None | Some(Value::Null) => DEFAULT_PAGE_SIZE,
        Some(size) => match size.as_u64() {
            Some(size) if (1..=MAX_PAGE_SIZE as u64).contains(&size) => size as usize,
            _ => {
                return Err(params.invalid(format!(
                    "page.size must be an integer from 1 to {MAX_PAGE_SIZE}"
                )))
            }
        },
    };
    let after = match page.get("after") {
        None | Some(Value::Null) => None,
        Some(Value::String(raw)) => Some(parse_after(raw).ok_or_else(|| {
            params.invalid("page.after must be a next that operation.list returned")
        })?),
        Some(_) => return Err(params.invalid("page.after must be a string")),
    };
    Ok((size, after))
}

impl OperationPack {
    /// One operation's header (A24.1). `words` keeps each namespace's newest word list across
    /// the headers of one call.
    async fn header(
        &self,
        row: &SqlRow,
        words: &mut HashMap<String, Option<WordList>>,
    ) -> Result<Value, RuntimeError> {
        let operation_id = col_text(row, "operation_id")?;
        let namespace = col_text(row, "namespace")?;
        let mut type_view = match (
            col_opt_text(row, "definition_namespace")?,
            col_opt_text(row, "definition_id")?,
            col_opt_i64(row, "definition_version")?,
            col_opt_text(row, "definition_digest")?,
        ) {
            (Some(type_namespace), Some(id), Some(version), Some(digest)) => Some(json!({
                "namespace": type_namespace,
                "id": id,
                "version": version,
                "digest": digest,
            })),
            _ => None,
        };
        let mut reader = self.runtime.sql().reader().await?;
        let records = reader
            .query_all(stmt(
                include_str!("../sql/operation-header-records.sql"),
                vec![text(&operation_id)],
            ))
            .await?;
        // Every record written adds one to the count, of whatever kind, so a reader that re-reads
        // only the operations that changed compares the count and the last recorded time.
        let mark = reader
            .query_row(stmt(
                include_str!("../sql/operation-header-mark.sql"),
                vec![text(&operation_id)],
            ))
            .await?;
        drop(reader);
        let (record_count, last_recorded_at) = match &mark {
            Some(mark) => (
                col_i64(mark, "records")?,
                col_opt_i64(mark, "recorded_at_us")?.map_or(Value::Null, format_time),
            ),
            None => (0, Value::Null),
        };
        let mut goals: Vec<String> = Vec::new();
        // The latest observation no record supersedes, in section 9's order: observed time,
        // then sequence.
        let mut latest: Option<((i64, i64), String, Option<crate::frontier::Identity>)> = None;
        for record in &records {
            let payload: Payload = serde_json::from_slice(&col_bytes(record, "payload_bytes")?)
                .map_err(|error| {
                    RuntimeError::Internal(format!(
                        "operation {operation_id}: record payload: {error}"
                    ))
                })?;
            match payload {
                Payload::Goal { goal } if !goals.contains(&goal) => goals.push(goal),
                // An operation opened with no type is typed by its typing record (A27.2), which
                // leaves the operation row as opened; `typed_by` names that record.
                Payload::Typing {
                    namespace: type_namespace,
                    type_id,
                    version,
                    digest,
                } if type_view.is_none() => {
                    type_view = Some(json!({
                        "namespace": type_namespace,
                        "id": type_id,
                        "version": version,
                        "digest": digest,
                        "typed_by": col_i64(record, "sequence")?,
                    }));
                }
                Payload::Observation { word, by, .. } => {
                    let at = (
                        col_i64(record, "observed_at_us")?,
                        col_i64(record, "sequence")?,
                    );
                    let later = match &latest {
                        Some((held, _, _)) => at > *held,
                        None => true,
                    };
                    if later {
                        latest = Some((at, word, by));
                    }
                }
                _ => {}
            }
        }
        let latest = match latest {
            None => Value::Null,
            Some(((observed_us, _), word, by)) => {
                // A type's status words carry no meaning (section 6); an untyped operation's
                // word means what the newest word list of its namespace says it means now.
                let means = if type_view.is_some() {
                    None
                } else {
                    let list = match words.get(&namespace) {
                        Some(list) => list.clone(),
                        None => {
                            let list = newest_word_list(&self.runtime, &namespace)
                                .await?
                                .map(|(_, list)| list);
                            words.insert(namespace.clone(), list.clone());
                            list
                        }
                    };
                    list.and_then(|list| {
                        list.words
                            .iter()
                            .find(|held| held.word == word)
                            .map(|held| held.means)
                    })
                };
                let mut latest =
                    json!({"word": word, "means": means, "observed_at": format_time(observed_us)});
                if let Some(by) = by {
                    latest["by"] = json!(by);
                }
                latest
            }
        };
        Ok(json!({
            "operation_id": operation_id,
            "namespace": namespace,
            "type": type_view,
            "parent": col_opt_text(row, "parent_operation_id")?,
            "opened_at": format_time(col_i64(row, "opened_at_us")?),
            "opened_unapproved": col_opt_i64(row, "opened_unapproved")?.map(|flag| flag != 0),
            "as_of": col_opt_i64(row, "opened_as_of_us")?.map_or(Value::Null, format_time),
            "goals": goals,
            "latest": latest,
            "records": record_count,
            "last_recorded_at": last_recorded_at,
        }))
    }

    pub(super) async fn get(
        &self,
        params: Params,
        token: &NamespaceToken,
    ) -> Result<Value, RuntimeError> {
        let id = params.str("id")?;
        let mut reader = self.runtime.sql().reader().await?;
        let row = reader
            .query_row(stmt(
                include_str!("../sql/operation-get.sql"),
                vec![text(&id)],
            ))
            .await?;
        drop(reader);
        // An operation in a namespace the call does not read is not found, as every read of
        // one operation answers it.
        let visible = match &row {
            Some(row) => token
                .visible_namespace_strs()
                .contains(&col_text(row, "namespace")?.as_str()),
            None => false,
        };
        match row {
            Some(row) if visible => self.header(&row, &mut HashMap::new()).await,
            _ => Err(RuntimeError::NotFound(format!("operation {id}"))),
        }
    }

    pub(super) async fn list(
        &self,
        params: Params,
        registry: &VerbRegistry,
        token: &NamespaceToken,
    ) -> Result<Value, RuntimeError> {
        let goal = params.opt_str("goal")?;
        let opened_from = params.time("opened_from")?;
        let opened_to = params.time("opened_to")?;
        if let (Some(from), Some(to)) = (opened_from, opened_to) {
            if from >= to {
                return Err(params.invalid("opened_from must be earlier than opened_to"));
            }
        }
        let typed = match params.opt_value("typed") {
            None => None,
            Some(Value::Bool(typed)) => Some(*typed),
            Some(_) => return Err(params.invalid("typed must be a boolean")),
        };
        let identity = params
            .opt_value("identity")
            .map(|identity| parse_read_identity(&params, "identity", identity))
            .transpose()?;
        let type_id = params.opt_str("type")?;
        let parent = params.opt_str("parent")?;
        let trace = params.opt_str("trace")?;
        if trace.is_none() && params.opt_value("voided").is_some() {
            return Err(params.invalid(
                "voided is read only with trace: it names the mode the trace key was taken in",
            ));
        }
        let voided = read_voided(&params)?;
        let (size, after) = read_page(&params)?;

        // goal, the opened range, typed, identity, type and parent are applied in the query; trace after
        // it (A24.2). Without trace the query reads one operation past the page to know whether
        // another follows; with it, one page traces at most MAX_TRACED_OPERATIONS (A24.3).
        let read = match trace {
            None => size,
            Some(_) => MAX_TRACED_OPERATIONS,
        };
        let mut rows: Vec<((i64, String), SqlRow)> = Vec::new();
        let mut reader = self.runtime.sql().reader().await?;
        for namespace in super::operation_namespaces(token) {
            let held = reader
                .query_all(stmt(
                    include_str!("../sql/operations-to-list.sql"),
                    vec![
                        text(namespace),
                        SqlValue::from_opt_i64(opened_from),
                        SqlValue::from_opt_i64(opened_to),
                        typed.map_or(SqlValue::Null, |typed| SqlValue::Integer(i64::from(typed))),
                        goal.as_deref().map_or(SqlValue::Null, text),
                        identity
                            .as_ref()
                            .map_or(SqlValue::Null, |identity| text(&identity.kind)),
                        identity
                            .as_ref()
                            .map_or(SqlValue::Null, |identity| text(&identity.key)),
                        after
                            .as_ref()
                            .map_or(SqlValue::Null, |after| SqlValue::Integer(after.opened_us)),
                        after
                            .as_ref()
                            .map_or(SqlValue::Null, |after| text(&after.id)),
                        type_id.as_deref().map_or(SqlValue::Null, text),
                        parent.as_deref().map_or(SqlValue::Null, text),
                        SqlValue::Integer(read as i64 + 1),
                    ],
                ))
                .await?;
            for row in held {
                let order = (
                    col_i64(&row, "opened_at_us")?,
                    col_text(&row, "operation_id")?,
                );
                rows.push((order, row));
            }
        }
        drop(reader);
        rows.sort_by(|(a, _), (b, _)| a.cmp(b));
        rows.truncate(read + 1);

        let mut words = HashMap::new();
        let mut lines = Lines::default();
        let mut headers = Vec::new();
        // How many of the rows read this page has passed.
        let mut passed = 0usize;
        for (_, row) in rows.iter().take(read) {
            if headers.len() == size {
                break;
            }
            passed += 1;
            if let Some(key) = &trace {
                let operation = col_text(row, "operation_id")?;
                let target = self.load_target(&operation, token).await?;
                let records = self.trace_records(&operation).await?;
                let traced = self
                    .traced(&target, &records, voided, registry, token, &mut lines)
                    .await?;
                // An operation trace refuses has no key, so no key selects it.
                if !traced.is_ok_and(|traced| traced.key == *key) {
                    continue;
                }
            }
            headers.push(self.header(row, &mut words).await?);
        }
        let next = match passed.checked_sub(1) {
            Some(last) if passed < rows.len() => Some(next_after(&rows[last].1)?),
            _ => None,
        };
        Ok(json!({ "headers": headers, "next": next }))
    }
}
