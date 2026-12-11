//! Note reads on Postgres, with the meanings the SQLite note store gives their filters.
//!
//! A filtered read keeps SQLite's population and order: the same namespace, deletion, kind,
//! status, tag, time and property predicates, the default `created_at DESC, id ASC` order and
//! the same refusals of field combinations. Property predicates compare as SQLite's
//! `json_extract` does (see [`crate::sqlite_json`]). What this store does not serve yet, the
//! RFC 3339 property filters and the instant order, it refuses by name.

use khive_storage::note::{
    FilterOp, NoteMailboxScope, NoteStatusSelector, NoteTagMode, NoteTimeOrder, PropertyFilter,
};
use khive_storage::{
    BoundedCount, Note, NoteFilter, NoteVisibility, Page, PageRequest, SeekCursor, SeekPage,
    SortDir, SqlValue, StorageCapability, StorageError, StorageResult,
};
use tokio_postgres::Row;
use uuid::Uuid;

use crate::params::Params;
use crate::sqlite_json::{json_path_keys, Cmp, JsonAt};
use crate::stores::PostgresStores;

const CAPABILITY: StorageCapability = StorageCapability::Notes;

/// The note columns under the alias `n`, in the order [`read_note`] takes them.
const NOTE_COLUMNS: &str = "n.id, n.namespace, n.kind, n.status, n.name, n.content, n.salience, \
     n.decay_factor, n.expires_at, n.properties, n.created_at, n.updated_at, n.deleted_at, \
     n.key, n.version";

const PROPERTIES: &str = "n.properties";

/// The default note order, as on SQLite.
const DEFAULT_ORDER: &str = "n.created_at DESC, n.id ASC";

/// The names SQLite's `json_type` returns.
const SQLITE_JSON_TYPES: [&str; 8] = [
    "true", "false", "integer", "real", "text", "array", "object", "null",
];

const TIME_ORDER_REFUSED: &str = "time_order requires a native-order page without property \
     order, unordered mode or cursors; fixed-order reads and filtered mutations do not support it";

const UNORDERED_REFUSED: &str =
    "NoteFilter.unordered is supported only by query_notes_filtered_count_free";

const AFTER_ON_COUNTED_PAGE: &str = "NoteFilter.after or after_instant (keyset pagination) is \
     not supported by this method: it computes an exact COUNT(*) total over the whole matching \
     set, which has no defined meaning paired with a seek boundary; use \
     query_notes_filtered_count_free instead, which seeks and returns total: None";

pub(crate) fn invalid(operation: &'static str, message: impl Into<String>) -> StorageError {
    StorageError::InvalidInput {
        capability: CAPABILITY,
        operation: operation.into(),
        message: message.into(),
    }
}

fn not_served(operation: &'static str, what: &str) -> StorageError {
    StorageError::Unsupported {
        capability: CAPABILITY,
        operation: operation.into(),
        message: format!("{what} is not served by the Postgres note store"),
    }
}

fn failed(operation: &'static str) -> impl Fn(tokio_postgres::Error) -> StorageError {
    move |error| StorageError::driver(CAPABILITY, operation, error)
}

/// A stored value that does not decode as its column's type.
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
            format!("notes.{column}: {error}"),
        ),
    )
}

/// One note from a row of [`NOTE_COLUMNS`].
fn read_note(row: &Row, operation: &'static str) -> StorageResult<Note> {
    let get = failed(operation);
    let id: String = row.try_get(0).map_err(&get)?;
    let properties: Option<String> = row.try_get(9).map_err(&get)?;
    Ok(Note {
        id: Uuid::parse_str(&id).map_err(|error| undecodable(operation, "id", error))?,
        namespace: row.try_get(1).map_err(&get)?,
        kind: row.try_get(2).map_err(&get)?,
        status: row.try_get(3).map_err(&get)?,
        name: row.try_get(4).map_err(&get)?,
        content: row.try_get(5).map_err(&get)?,
        salience: row.try_get(6).map_err(&get)?,
        decay_factor: row.try_get(7).map_err(&get)?,
        expires_at: row.try_get(8).map_err(&get)?,
        properties: properties
            .map(|text| {
                serde_json::from_str(&text)
                    .map_err(|error| undecodable(operation, "properties", error))
            })
            .transpose()?,
        created_at: row.try_get(10).map_err(&get)?,
        updated_at: row.try_get(11).map_err(&get)?,
        deleted_at: row.try_get(12).map_err(&get)?,
        key: row.try_get(13).map_err(&get)?,
        version: row.try_get(14).map_err(&get)?,
    })
}

fn read_notes(rows: &[Row], operation: &'static str) -> StorageResult<Vec<Note>> {
    rows.iter().map(|row| read_note(row, operation)).collect()
}

/// The single count a `SELECT count(*)` returns.
fn read_count(rows: &[Row], operation: &'static str) -> StorageResult<u64> {
    let count: i64 = match rows.first() {
        Some(row) => row.try_get(0).map_err(failed(operation))?,
        None => 0,
    };
    u64::try_from(count).map_err(|error| undecodable(operation, "count", error))
}

fn path_keys(path: &str, operation: &'static str) -> StorageResult<Vec<String>> {
    json_path_keys(path).ok_or_else(|| {
        invalid(
            operation,
            format!("invalid JSON path for note filter: {path:?}"),
        )
    })
}

fn page_offset(page: &PageRequest, operation: &'static str) -> StorageResult<i64> {
    i64::try_from(page.offset).map_err(|_| {
        invalid(
            operation,
            format!(
                "PageRequest: offset must be <= i64::MAX, got {}",
                page.offset
            ),
        )
    })
}

/// The kind of read a filter is given to, which decides the fields it accepts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NoteRead {
    /// An offset page with its exact total.
    Counted,
    /// An offset or seek page without a total.
    CountFree,
    /// Up to a bound of rows in one statement.
    Bounded,
    /// A page in insertion-sequence order.
    Sequence,
    /// A count, which ignores ordering.
    Count,
}

pub(crate) fn validate_time_order(
    filter: &NoteFilter,
    operation: &'static str,
    supported: bool,
) -> StorageResult<()> {
    if filter.time_order.is_some()
        && (!supported
            || filter.order_by.is_some()
            || filter.order_by_instant
            || filter.unordered
            || filter.after.is_some()
            || filter.after_instant.is_some())
    {
        return Err(invalid(operation, TIME_ORDER_REFUSED));
    }
    Ok(())
}

/// Refuse what SQLite refuses for this read, then what this store does not serve.
/// `nonzero_offset` is whether the page starts past its first row.
pub(crate) fn validate(
    filter: &NoteFilter,
    operation: &'static str,
    read: NoteRead,
    nonzero_offset: bool,
) -> StorageResult<()> {
    use NoteRead::{Bounded, Count, CountFree, Counted, Sequence};

    match read {
        Count => {}
        Sequence => {
            validate_time_order(filter, operation, false)?;
            if filter.order_by.is_some() {
                return Err(invalid(
                    operation,
                    "custom order_by is not compatible with insertion-sequence pagination",
                ));
            }
        }
        Counted | Bounded => {
            validate_time_order(filter, operation, true)?;
            if filter.unordered {
                return Err(invalid(operation, UNORDERED_REFUSED));
            }
        }
        CountFree => validate_time_order(filter, operation, true)?,
    }
    for property in &filter.property_filters {
        path_keys(&property.json_path, operation)?;
    }
    if matches!(read, Counted | CountFree | Bounded) {
        if let Some((path, _)) = &filter.order_by {
            path_keys(path, operation)?;
        }
    }
    let paged = matches!(read, Counted | CountFree);
    if paged
        && filter.order_by_instant
        && !matches!(filter.order_by.as_ref(), Some((_, SortDir::Asc)))
    {
        return Err(invalid(
            operation,
            "order_by_instant requires an ascending property order",
        ));
    }
    let seeks = filter.after.is_some() || filter.after_instant.is_some();
    if read == Counted && seeks {
        return Err(invalid(operation, AFTER_ON_COUNTED_PAGE));
    }
    if read == CountFree {
        if filter.order_by_instant && filter.unordered {
            return Err(invalid(
                operation,
                "order_by_instant is incompatible with unordered pages",
            ));
        }
        if filter.after_instant.is_some() && !filter.order_by_instant {
            return Err(invalid(
                operation,
                "after_instant requires order_by_instant",
            ));
        }
        if filter.after.is_some() && filter.after_instant.is_some() {
            return Err(invalid(
                operation,
                "after and after_instant are mutually exclusive",
            ));
        }
        if filter.after.is_some() && filter.order_by.is_some() {
            return Err(invalid(
                operation,
                "NoteFilter.after is incompatible with a custom order_by; it is defined only \
                 over the default created_at DESC, id ASC order",
            ));
        }
        if seeks && nonzero_offset {
            return Err(invalid(
                operation,
                "NoteFilter.after or after_instant and a non-zero PageRequest.offset are \
                 mutually exclusive pagination strategies; pass offset: 0",
            ));
        }
    }
    if paged && filter.order_by_instant {
        return Err(not_served(operation, "ordering by an RFC 3339 instant"));
    }
    Ok(())
}

/// The exclusive upper bound of the strings that start with `prefix`, in byte order: the
/// prefix with its last code point incremented, after dropping any trailing `char::MAX`.
/// `None` when no such bound exists (an empty prefix, or one of `char::MAX` only).
pub(crate) fn text_prefix_upper_bound(prefix: &str) -> Option<String> {
    let mut chars: Vec<char> = prefix.chars().collect();
    while let Some(last) = chars.pop() {
        let mut next = u32::from(last) + 1;
        if (0xD800..=0xDFFF).contains(&next) {
            next = 0xE000;
        }
        if let Some(next) = char::from_u32(next) {
            chars.push(next);
            return Some(chars.into_iter().collect());
        }
    }
    None
}

fn at_key(key: &str, params: &mut Params) -> JsonAt {
    JsonAt::new(PROPERTIES, vec![key.to_owned()], params)
}

/// A text tag in the note's `properties.tags` array equal to `tag` with ASCII case folded,
/// as SQLite's `COLLATE NOCASE` compares.
fn tag_predicate(tag: &str, params: &mut Params) -> String {
    format!(
        "EXISTS (SELECT 1 FROM json_array_elements(CASE WHEN json_typeof({PROPERTIES}::json -> \
         'tags') = 'array' THEN {PROPERTIES}::json -> 'tags' ELSE '[]'::json END) AS tag(value) \
         WHERE json_typeof(tag.value) = 'string' \
         AND lower((tag.value #>> '{{}}') COLLATE \"C\") = {})",
        params.text(tag.to_ascii_lowercase())
    )
}

/// SQLite's `json_extract(...) IN (values)` for a nonempty set.
fn equals_any(at: &JsonAt, values: &[SqlValue], params: &mut Params) -> String {
    let terms: Vec<String> = values
        .iter()
        .map(|value| at.compare(Cmp::Eq, value, params))
        .collect();
    format!("({})", terms.join(" OR "))
}

/// One property predicate, with the meaning the SQLite note filter gives it.
fn property_predicate(
    property: &PropertyFilter,
    operation: &'static str,
    params: &mut Params,
) -> StorageResult<String> {
    let keys = path_keys(&property.json_path, operation)?;
    let value = &property.value;
    let at = |params: &mut Params| JsonAt::new(PROPERTIES, keys.clone(), params);
    let compared = |cmp: Cmp, params: &mut Params| at(params).compare(cmp, value, params);
    Ok(match &property.op {
        FilterOp::Eq => compared(Cmp::Eq, params),
        FilterOp::Ne => compared(Cmp::Ne, params),
        FilterOp::Lt => compared(Cmp::Lt, params),
        FilterOp::Lte => compared(Cmp::Lte, params),
        FilterOp::Gt => compared(Cmp::Gt, params),
        FilterOp::Gte => compared(Cmp::Gte, params),
        FilterOp::EqOrMissing => {
            let at = at(params);
            format!(
                "({} OR {})",
                at.compare(Cmp::Eq, value, params),
                at.is_null()
            )
        }
        FilterOp::EqOrMissingIndexed => {
            // `ifnull(json_extract(...), '') = value`: a missing or null value is the empty
            // text, which only an empty text value equals.
            let at = at(params);
            let equal = at.compare(Cmp::Eq, value, params);
            if matches!(value, SqlValue::Text(text) if text.is_empty()) {
                format!("({equal} OR {})", at.is_null())
            } else {
                equal
            }
        }
        FilterOp::TextEqOrNonText => {
            if matches!(value, SqlValue::Null) {
                "FALSE".to_owned()
            } else {
                let at = at(params);
                format!(
                    "(CASE WHEN {} THEN {} ELSE TRUE END)",
                    at.is_string(),
                    at.compare(Cmp::Eq, value, params)
                )
            }
        }
        FilterOp::TextInOrNonText(values) => {
            let at = at(params);
            let matched = if values.is_empty() {
                "FALSE".to_owned()
            } else {
                equals_any(&at, values, params)
            };
            format!(
                "(CASE WHEN {} THEN {matched} ELSE TRUE END)",
                at.is_string()
            )
        }
        FilterOp::MissingNullOrSpaceEmptyText => {
            let at = at(params);
            format!("({} OR btrim({}, ' ') = '')", at.is_null(), at.string())
        }
        FilterOp::TrueOrTextTrue => {
            let at = at(params);
            format!(
                "({} = 'true' OR {})",
                at.string(),
                at.has_sqlite_type("true")
            )
        }
        FilterOp::StrictRfc3339Valid
        | FilterOp::StrictRfc3339Lte
        | FilterOp::Rfc3339Valid
        | FilterOp::Rfc3339Gte
        | FilterOp::Rfc3339Lte
        | FilterOp::Rfc3339LteOrInvalid => {
            return Err(not_served(
                operation,
                &format!("the {:?} property filter", property.op),
            ));
        }
        FilterOp::JsonTypeMissingOrNullIndexed => at(params).is_null(),
        FilterOp::EqOrLegacyIndexed => {
            // A missing or null value, or a present value equal to `value` that is not the
            // empty string.
            let at = at(params);
            format!(
                "({} OR ({} AND {} IS DISTINCT FROM ''))",
                at.is_null(),
                at.compare(Cmp::Eq, value, params),
                at.string()
            )
        }
        FilterOp::JsonTypeEq => match value {
            SqlValue::Text(name) => at(params).has_sqlite_type(name),
            _ => "FALSE".to_owned(),
        },
        FilterOp::JsonTypeMissing => at(params).is_missing(),
        FilterOp::JsonTypeNeMissing => {
            let name = match value {
                SqlValue::Text(name) if SQLITE_JSON_TYPES.contains(&name.as_str()) => name,
                other => {
                    return Err(invalid(
                        operation,
                        format!(
                            "json_type comparison value must be one of SQLite's json_type \
                             strings ({SQLITE_JSON_TYPES:?}), got {other:?}"
                        ),
                    ));
                }
            };
            let at = at(params);
            format!("({} OR NOT {})", at.is_missing(), at.has_sqlite_type(name))
        }
        FilterOp::In(values) => {
            if values.is_empty() {
                "FALSE".to_owned()
            } else {
                equals_any(&at(params), values, params)
            }
        }
        FilterOp::NotInOrMissing(values) => {
            if values.is_empty() {
                "TRUE".to_owned()
            } else if values.iter().any(|value| matches!(value, SqlValue::Null)) {
                // `NOT IN` over a set holding NULL is never true for a present value.
                at(params).is_null()
            } else {
                let at = at(params);
                format!(
                    "({} OR NOT {})",
                    at.is_null(),
                    equals_any(&at, values, params)
                )
            }
        }
        FilterOp::TextStartsWithIndexed => {
            let SqlValue::Text(prefix) = value else {
                return Err(invalid(
                    operation,
                    "TextStartsWithIndexed takes a text prefix in PropertyFilter.value",
                ));
            };
            let at = at(params);
            let low = params.text(prefix.clone());
            match text_prefix_upper_bound(prefix) {
                Some(upper) => {
                    let high = params.text(upper);
                    at.text_between(&low, &high)
                }
                None => at.string_at_least(&low),
            }
        }
        FilterOp::TextColonPrefixBucketIndexed => {
            let SqlValue::Text(prefix) = value else {
                return Err(invalid(
                    operation,
                    "TextColonPrefixBucketIndexed takes a text prefix",
                ));
            };
            if prefix
                .strip_suffix(':')
                .is_none_or(|head| head.is_empty() || head.contains(':'))
            {
                return Err(invalid(
                    operation,
                    "TextColonPrefixBucketIndexed requires one trailing colon",
                ));
            }
            let at = at(params);
            at.colon_bucket(&params.text(prefix.clone()))
        }
    })
}

/// The rows a mailbox reader may see: every row that is not a message, an inbound message
/// to the actor, an outbound message from the actor, and with `legacy_local` the rows from
/// before routing.
fn mailbox_predicate(scope: &NoteMailboxScope, params: &mut Params) -> String {
    let actor = params.text(scope.actor_id.clone());
    let direction = at_key("direction", params);
    let to = at_key("to_actor", params);
    let from = at_key("from_actor", params);
    let (inbound_legacy, outbound_legacy, unrouted) = if scope.legacy_local {
        (
            format!(" OR {}", to.is_null()),
            format!(" OR {}", from.is_null()),
            format!(
                " OR ({} AND NOT {} AND NOT {})",
                direction.is_null(),
                from.is_string(),
                to.is_string()
            ),
        )
    } else {
        Default::default()
    };
    let direction = direction.string();
    format!(
        "(n.kind <> 'message' OR ({direction} = 'inbound' AND ({} = {actor}{inbound_legacy})) \
         OR ({direction} = 'outbound' AND ({} = {actor}{outbound_legacy})){unrouted})",
        to.string(),
        from.string()
    )
}

/// The WHERE clause of a read of the notes under the alias `n` that `filter` selects in
/// `namespace`, or in its listed namespaces when it has any.
pub(crate) fn note_where(
    namespace: &str,
    filter: &NoteFilter,
    operation: &'static str,
    params: &mut Params,
) -> StorageResult<String> {
    let mut terms = vec![if filter.namespaces.is_empty() {
        format!("n.namespace = {}", params.text(namespace))
    } else {
        format!(
            "n.namespace = ANY({})",
            params.texts(filter.namespaces.clone())
        )
    }];
    if !filter.include_deleted {
        terms.push("n.deleted_at IS NULL".to_owned());
    }
    if let Some(kind) = &filter.kind {
        terms.push(format!("n.kind = {}", params.text(kind.clone())));
    }
    if let Some(since) = filter.min_updated_at {
        terms.push(format!("n.updated_at >= {}", params.int(since)));
    }
    if !filter.tags.is_empty() {
        let tags: Vec<String> = filter
            .tags
            .iter()
            .map(|tag| tag_predicate(tag, params))
            .collect();
        let join = match filter.tag_mode {
            NoteTagMode::Any => " OR ",
            NoteTagMode::All => " AND ",
        };
        terms.push(format!("({})", tags.join(join)));
    }
    for property in &filter.property_filters {
        terms.push(property_predicate(property, operation, params)?);
    }
    if let Some(min) = filter.min_created_at {
        terms.push(format!("n.created_at >= {}", params.int(min)));
    }
    if let Some(max) = filter.max_created_at {
        terms.push(format!("n.created_at <= {}", params.int(max)));
    }
    if let Some(max) = filter.max_expires_at {
        terms.push(format!("n.expires_at <= {}", params.int(max)));
    }
    if let Some(cutoff) = filter.expiry_fallback {
        let expiry = params.int(cutoff.expires_at_or_before);
        let creation = params.int(cutoff.created_at_or_before);
        terms.push(format!(
            "((n.expires_at IS NOT NULL AND n.expires_at <= {expiry}) \
             OR (n.expires_at IS NULL AND n.created_at <= {creation}))"
        ));
    }
    if let Some(scope) = &filter.mailbox {
        terms.push(mailbox_predicate(scope, params));
    }
    if let Some(status) = filter.note_status {
        if status != NoteStatusSelector::Any {
            terms.push(format!("n.status = {}", params.text(status.as_str())));
        }
    }
    Ok(format!(" WHERE {}", terms.join(" AND ")))
}

fn time_order_sql(order: NoteTimeOrder) -> &'static str {
    match order {
        // SQLite sorts NULL first in ascending order.
        NoteTimeOrder::ExpiresAt => "n.expires_at ASC NULLS FIRST, n.id ASC",
        NoteTimeOrder::ExpiresAtOrCreatedAt => "COALESCE(n.expires_at, n.created_at) ASC, n.id ASC",
        NoteTimeOrder::UpdatedAt => "n.updated_at ASC, n.id ASC",
    }
}

/// The ORDER BY of a page, or `None` for an unordered count-free page. A property order
/// breaks ties by id in its own direction on a page and ascending on a bounded read, as on
/// SQLite.
pub(crate) fn page_order(
    filter: &NoteFilter,
    read: NoteRead,
    operation: &'static str,
    params: &mut Params,
) -> StorageResult<Option<String>> {
    if let Some(order) = filter.time_order {
        return Ok(Some(time_order_sql(order).to_owned()));
    }
    if filter.unordered && read == NoteRead::CountFree {
        return Ok(None);
    }
    Ok(Some(match &filter.order_by {
        Some((path, direction)) => {
            let direction = match direction {
                SortDir::Asc => "ASC",
                SortDir::Desc => "DESC",
            };
            let at = JsonAt::new(PROPERTIES, path_keys(path, operation)?, params);
            let id_direction = if read == NoteRead::Bounded {
                "ASC"
            } else {
                direction
            };
            format!("{}, n.id {id_direction}", at.order_key(direction))
        }
        None => DEFAULT_ORDER.to_owned(),
    }))
}

impl PostgresStores {
    async fn note_rows(
        &self,
        operation: &'static str,
        sql: &str,
        params: &Params,
    ) -> StorageResult<Vec<Row>> {
        let mut results = self
            .read_statements(CAPABILITY, operation, &[(sql, params)])
            .await?;
        Ok(results.pop().unwrap_or_default())
    }

    /// The notes `ids` names, live only or whatever their deletion state. Missing ids are
    /// omitted, and the order is unspecified.
    pub(crate) async fn notes_by_id(
        &self,
        operation: &'static str,
        ids: &[Uuid],
        live_only: bool,
    ) -> StorageResult<Vec<Note>> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let mut params = Params::default();
        let sql = format!(
            "SELECT {NOTE_COLUMNS} FROM {} n WHERE n.id = ANY({}){}",
            self.table("notes"),
            params.texts(ids.iter().map(Uuid::to_string).collect()),
            if live_only {
                " AND n.deleted_at IS NULL"
            } else {
                ""
            }
        );
        read_notes(&self.note_rows(operation, &sql, &params).await?, operation)
    }

    /// The namespace and deletion time of each note `ids` names; missing ids are omitted.
    pub(crate) async fn note_visibility(&self, ids: &[Uuid]) -> StorageResult<Vec<NoteVisibility>> {
        const OPERATION: &str = "get_note_visibility_batch";
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let mut params = Params::default();
        let sql = format!(
            "SELECT n.id, n.namespace, n.deleted_at FROM {} n WHERE n.id = ANY({})",
            self.table("notes"),
            params.texts(ids.iter().map(Uuid::to_string).collect())
        );
        let get = failed(OPERATION);
        self.note_rows(OPERATION, &sql, &params)
            .await?
            .iter()
            .map(|row| {
                let id: String = row.try_get(0).map_err(&get)?;
                Ok(NoteVisibility {
                    id: Uuid::parse_str(&id)
                        .map_err(|error| undecodable(OPERATION, "id", error))?,
                    namespace: row.try_get(1).map_err(&get)?,
                    deleted_at: row.try_get(2).map_err(&get)?,
                })
            })
            .collect()
    }

    /// The insertion sequence of the note `id` names.
    pub(crate) async fn note_sequence_of(&self, id: Uuid) -> StorageResult<Option<i64>> {
        const OPERATION: &str = "note_sequence";
        let mut params = Params::default();
        let sql = format!(
            "SELECT seq FROM {} WHERE note_id = {}",
            self.table("notes_seq"),
            params.text(id.to_string())
        );
        self.note_rows(OPERATION, &sql, &params)
            .await?
            .first()
            .map(|row| row.try_get(0).map_err(failed(OPERATION)))
            .transpose()
    }

    /// The live notes holding `key` in `namespace`, of `kind` when given, by kind.
    pub(crate) async fn live_notes_by_key(
        &self,
        namespace: &str,
        key: &str,
        kind: Option<&str>,
    ) -> StorageResult<Vec<Note>> {
        const OPERATION: &str = "get_live_notes_by_key";
        let filter = NoteFilter {
            kind: kind.map(str::to_owned),
            ..Default::default()
        };
        let mut params = Params::default();
        let where_sql = note_where(namespace, &filter, OPERATION, &mut params)?;
        let sql = format!(
            "SELECT {NOTE_COLUMNS} FROM {} n{where_sql} AND n.key = {} ORDER BY n.kind ASC",
            self.table("notes"),
            params.text(key)
        );
        read_notes(&self.note_rows(OPERATION, &sql, &params).await?, OPERATION)
    }

    /// One page of the notes `filter` selects: with its total from the same snapshot when
    /// `read` is [`NoteRead::Counted`], or without one when it is [`NoteRead::CountFree`],
    /// which also seeks past `filter.after`.
    pub(crate) async fn note_page(
        &self,
        operation: &'static str,
        namespace: &str,
        filter: &NoteFilter,
        page: PageRequest,
        read: NoteRead,
    ) -> StorageResult<Page<Note>> {
        validate(filter, operation, read, page.offset != 0)?;
        let offset = page_offset(&page, operation)?;
        let notes = self.table("notes");

        if let (NoteRead::CountFree, Some(after)) = (read, &filter.after) {
            if page.limit == 0 {
                return Ok(Page {
                    items: Vec::new(),
                    total: None,
                });
            }
            let base = NoteFilter {
                after: None,
                ..filter.clone()
            };
            let mut params = Params::default();
            let where_sql = note_where(namespace, &base, operation, &mut params)?;
            let created = params.int(after.created_at);
            let id = params.text(after.id.to_string());
            let limit = params.int(i64::from(page.limit));
            // The rows after the boundary in the default order.
            let sql = format!(
                "SELECT {NOTE_COLUMNS} FROM {notes} n{where_sql} \
                 AND ((n.created_at = {created} AND n.id > {id}) OR n.created_at < {created}) \
                 ORDER BY {DEFAULT_ORDER} LIMIT {limit}"
            );
            let items = read_notes(&self.note_rows(operation, &sql, &params).await?, operation)?;
            return Ok(Page { items, total: None });
        }

        let mut count_params = Params::default();
        let count_sql = match read {
            NoteRead::Counted => Some(format!(
                "SELECT count(*) FROM {notes} n{}",
                note_where(namespace, filter, operation, &mut count_params)?
            )),
            _ => None,
        };
        let mut params = Params::default();
        let where_sql = note_where(namespace, filter, operation, &mut params)?;
        let order = page_order(filter, read, operation, &mut params)?
            .map(|order| format!(" ORDER BY {order}"))
            .unwrap_or_default();
        let limit = params.int(i64::from(page.limit));
        let offset = params.int(offset);
        let page_sql = format!(
            "SELECT {NOTE_COLUMNS} FROM {notes} n{where_sql}{order} LIMIT {limit} OFFSET {offset}"
        );

        let mut statements = Vec::with_capacity(2);
        if let Some(count_sql) = &count_sql {
            statements.push((count_sql.as_str(), &count_params));
        }
        statements.push((page_sql.as_str(), &params));
        let mut results = self
            .read_statements(CAPABILITY, operation, &statements)
            .await?;
        let rows = results.pop().unwrap_or_default();
        let total = match results.pop() {
            Some(count) => Some(read_count(&count, operation)?),
            None => None,
        };
        Ok(Page {
            items: read_notes(&rows, operation)?,
            total,
        })
    }

    /// Up to `max_rows + 1` of the notes `filter` selects, in one statement.
    pub(crate) async fn notes_bounded(
        &self,
        namespace: &str,
        filter: &NoteFilter,
        max_rows: u32,
    ) -> StorageResult<Vec<Note>> {
        const OPERATION: &str = "query_notes_filtered_bounded";
        validate(filter, OPERATION, NoteRead::Bounded, false)?;
        let mut params = Params::default();
        let where_sql = note_where(namespace, filter, OPERATION, &mut params)?;
        let order = page_order(filter, NoteRead::Bounded, OPERATION, &mut params)?
            .unwrap_or_else(|| DEFAULT_ORDER.to_owned());
        let limit = params.int(i64::from(max_rows) + 1);
        let sql = format!(
            "SELECT {NOTE_COLUMNS} FROM {} n{where_sql} ORDER BY {order} LIMIT {limit}",
            self.table("notes")
        );
        read_notes(&self.note_rows(OPERATION, &sql, &params).await?, OPERATION)
    }

    /// The number of notes each filter selects, all in one snapshot; with `cap`, each count
    /// stops at `cap + 1`.
    pub(crate) async fn note_counts(
        &self,
        operation: &'static str,
        namespace: &str,
        filters: &[NoteFilter],
        cap: Option<u32>,
    ) -> StorageResult<Vec<u64>> {
        let notes = self.table("notes");
        let mut built = Vec::with_capacity(filters.len());
        for filter in filters {
            validate(filter, operation, NoteRead::Count, false)?;
            let mut params = Params::default();
            let where_sql = note_where(namespace, filter, operation, &mut params)?;
            let sql = match cap {
                Some(cap) => format!(
                    "SELECT count(*) FROM (SELECT 1 FROM {notes} n{where_sql} LIMIT {}) bounded",
                    params.int(i64::from(cap) + 1)
                ),
                None => format!("SELECT count(*) FROM {notes} n{where_sql}"),
            };
            built.push((sql, params));
        }
        if built.is_empty() {
            return Ok(Vec::new());
        }
        let statements: Vec<(&str, &Params)> = built
            .iter()
            .map(|(sql, params)| (sql.as_str(), params))
            .collect();
        self.read_statements(CAPABILITY, operation, &statements)
            .await?
            .iter()
            .map(|rows| read_count(rows, operation))
            .collect()
    }

    /// Each filter's count bounded by `cap`, in one snapshot.
    pub(crate) async fn bounded_note_counts(
        &self,
        namespace: &str,
        filters: &[NoteFilter],
        cap: u32,
    ) -> StorageResult<Vec<BoundedCount>> {
        let cap_count = u64::from(cap);
        Ok(self
            .note_counts(
                "count_notes_filtered_bounded_in_snapshot",
                namespace,
                filters,
                Some(cap),
            )
            .await?
            .into_iter()
            .map(|observed| BoundedCount {
                count: observed.min(cap_count),
                cap: cap_count,
                saturated: observed > cap_count,
            })
            .collect())
    }

    /// The live notes of `kind`, when given, across `namespaces`.
    pub(crate) async fn live_note_count(
        &self,
        operation: &'static str,
        namespace: &str,
        namespaces: Vec<String>,
        kind: Option<&str>,
    ) -> StorageResult<u64> {
        let filter = NoteFilter {
            kind: kind.map(str::to_owned),
            namespaces,
            ..Default::default()
        };
        let counts = self
            .note_counts(operation, namespace, &[filter], None)
            .await?;
        Ok(counts.first().copied().unwrap_or(0))
    }

    /// Live notes that are not messages, counted by kind across `namespaces`, only those
    /// annotating `annotates` when it is given.
    pub(crate) async fn note_counts_by_kind(
        &self,
        namespaces: &[String],
        annotates: Option<Uuid>,
    ) -> StorageResult<Vec<(String, u64)>> {
        const OPERATION: &str = "count_notes_by_kind";
        let mut params = Params::default();
        let mut sql = format!(
            "SELECT n.kind, count(*) FROM {} n WHERE n.deleted_at IS NULL \
             AND n.kind <> 'message' AND n.namespace = ANY({})",
            self.table("notes"),
            params.texts(namespaces.to_vec())
        );
        if let Some(anchor) = annotates {
            sql.push_str(&format!(
                " AND n.id IN (SELECT e.source_id FROM {} e WHERE e.target_id = {} \
                 AND e.relation = 'annotates' AND e.deleted_at IS NULL)",
                self.table("graph_edges"),
                params.text(anchor.to_string())
            ));
        }
        sql.push_str(" GROUP BY n.kind");
        let get = failed(OPERATION);
        self.note_rows(OPERATION, &sql, &params)
            .await?
            .iter()
            .map(|row| {
                let kind: String = row.try_get(0).map_err(&get)?;
                let count: i64 = row.try_get(1).map_err(&get)?;
                let count =
                    u64::try_from(count).map_err(|error| undecodable(OPERATION, "count", error))?;
                Ok((kind, count))
            })
            .collect()
    }

    /// A page of the notes `filter` selects in insertion-sequence order, after `after`.
    pub(crate) async fn notes_after_sequence(
        &self,
        namespace: &str,
        filter: &NoteFilter,
        after: Option<SeekCursor>,
        limit: u32,
    ) -> StorageResult<SeekPage<Note>> {
        const OPERATION: &str = "query_notes_filtered_after";
        validate_time_order(filter, OPERATION, false)?;
        if limit == 0 {
            return Ok(SeekPage::default());
        }
        validate(filter, OPERATION, NoteRead::Sequence, false)?;
        let mut params = Params::default();
        let mut where_sql = note_where(namespace, filter, OPERATION, &mut params)?;
        if let Some(cursor) = after {
            where_sql.push_str(&format!(" AND s.seq > {}", params.int(cursor.sequence)));
        }
        let probe = params.int(i64::from(limit) + 1);
        let sql = format!(
            "SELECT {NOTE_COLUMNS}, s.seq FROM {} s JOIN {} n ON n.id = s.note_id{where_sql} \
             ORDER BY s.seq ASC LIMIT {probe}",
            self.table("notes_seq"),
            self.table("notes"),
        );
        let mut entries = self
            .note_rows(OPERATION, &sql, &params)
            .await?
            .iter()
            .map(|row| {
                let sequence: i64 = row.try_get(15).map_err(failed(OPERATION))?;
                Ok((read_note(row, OPERATION)?, sequence))
            })
            .collect::<StorageResult<Vec<_>>>()?;
        let limit = limit as usize;
        let has_more = entries.len() > limit;
        entries.truncate(limit);
        let next_after = if has_more {
            entries.last().map(|(note, sequence)| SeekCursor {
                sequence: *sequence,
                id: note.id,
            })
        } else {
            None
        };
        Ok(SeekPage {
            items: entries.into_iter().map(|(note, _)| note).collect(),
            next_after,
        })
    }
}

#[cfg(test)]
#[path = "note_query_tests.rs"]
mod tests;
