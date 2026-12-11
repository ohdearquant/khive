//! Forum topics (ADR-040, forum topics amendment): a named thread whose numbered posts reach the
//! inbox of every current participant. This module holds the three write verbs,
//! `comm.topic_open`, `comm.post` and `comm.topic_members`, and the refusals the pairwise verbs
//! owe a topic.

use std::any::Any;
use std::collections::BTreeSet;

use chrono::Utc;
use serde_json::{json, Value};
use uuid::Uuid;

use khive_runtime::embedding_warning::add_embedding_truncation_warning;
use khive_runtime::keyed_message::{
    create_keyed_message_pair_with_extra_statements, find_keyed_message_holder, KeyedMessageWrite,
};
use khive_runtime::retrieval::EmbeddingTruncationReport;
use khive_runtime::{AtomicNoteSpec, KhiveRuntime, NamespaceToken, RuntimeError};
use khive_storage::note::{FilterOp, NoteFilter, PropertyFilter};
use khive_storage::types::{PageRequest, SqlColumnError, SqlRow, SqlStatement, SqlValue};
use khive_storage::{NewAttachment, SqlAccess, SqlDialect, StorageCapability, StorageError};
use khive_types::{Details, KhiveError};

use crate::idempotency::MessageIdentity;
use crate::inbox_signal::InboxSignal;
use crate::message::{short_id, COMM_SCHEMA_VERSION};
use crate::params::{deser, PostParams, TopicMembersParams, TopicOpenParams};
use crate::queries::{self, Query};

use super::validation::validate_actor_label;

/// Current participants of one topic, the opener and the caller included.
const MAX_PARTICIPANTS: usize = 64;
/// Distinct labels one `participants`, `add` or `remove` list may name.
const MAX_LABELS: usize = 64;
const MAX_TITLE_CHARS: usize = 200;
const MAX_CITES: usize = 16;
const TAGS: [&str; 3] = ["decision", "question", "ask"];
/// The first attempt and up to three retries after a concurrent post or membership change.
const ATTEMPTS: usize = 4;

/// A topic row as one attempt of a write read it.
struct Topic {
    id: String,
    slug: String,
    title: String,
    opened_by: String,
    last_number: i64,
    member_revision: i64,
}

fn column<T>(read: Result<T, SqlColumnError>) -> Result<T, RuntimeError> {
    read.map_err(|error| RuntimeError::Internal(format!("comm topic row: {error}")))
}

impl Topic {
    fn from_row(row: &SqlRow) -> Result<Self, RuntimeError> {
        Ok(Self {
            id: column(row.text("id"))?.to_owned(),
            slug: column(row.text("slug"))?.to_owned(),
            title: column(row.text("title"))?.to_owned(),
            opened_by: column(row.text("opened_by"))?.to_owned(),
            last_number: column(row.i64("last_number"))?,
            member_revision: column(row.i64("member_revision"))?,
        })
    }
}

fn text(value: &str) -> SqlValue {
    SqlValue::Text(value.to_owned())
}

fn refused(error: KhiveError, reason: &'static str) -> RuntimeError {
    error
        .with_details(Details::new_owned([("reason", reason.to_owned())]))
        .into()
}

/// The refusal `comm.reply` on a post copy and `comm.send` into a topic's thread return: either
/// would write a pairwise message into the topic's thread that the other participants never see.
pub(crate) fn topic_post_refusal(verb: &str) -> RuntimeError {
    refused(
        KhiveError::invalid_input(format!(
            "{verb}: this thread is a forum topic; write to it with comm.post"
        )),
        "topic_post",
    )
}

/// Whether `thread_id` (canonical form) is the thread of a topic in the caller's namespace. Read
/// from the posts, which carry the topic id as both `thread_id` and `topic.id`, so the check needs
/// no topic table.
pub(crate) async fn thread_is_topic(
    runtime: &KhiveRuntime,
    token: &NamespaceToken,
    thread_id: &str,
) -> Result<bool, RuntimeError> {
    let filter = NoteFilter {
        kind: Some("message".to_string()),
        property_filters: vec![
            PropertyFilter {
                json_path: "$.thread_id".to_string(),
                op: FilterOp::Eq,
                value: text(thread_id),
            },
            PropertyFilter {
                json_path: "$.topic.id".to_string(),
                op: FilterOp::Eq,
                value: text(thread_id),
            },
        ],
        ..Default::default()
    };
    let page = runtime
        .notes_async(token)
        .await?
        .query_notes_filtered_count_free(
            token.namespace().as_str(),
            &filter,
            PageRequest {
                limit: 1,
                offset: 0,
            },
        )
        .await?;
    Ok(!page.items.is_empty())
}

fn topic_busy(verb: &str) -> RuntimeError {
    refused(
        KhiveError::unavailable(format!(
            "{verb}: another post or membership change committed first on every attempt; retry"
        )),
        "topic_busy",
    )
}

fn over_cap(verb: &str) -> RuntimeError {
    RuntimeError::InvalidInput(format!(
        "{verb}: a topic holds at most {MAX_PARTICIPANTS} current participants, the opener and \
         the caller included"
    ))
}

/// Verify that the topic tables and partial unique index exist. A reader answers whether all
/// three objects are present so a store that has them never waits for the writer. On SQLite, a
/// composition that has not applied the schema plan lazily creates them; on Postgres, request
/// paths never run DDL and refuse with the missing pack migration name instead.
#[cfg(test)]
async fn ensure_topic_schema(runtime: &KhiveRuntime) -> Result<(), RuntimeError> {
    ensure_topic_tables(runtime.sql().as_ref()).await
}

async fn ensure_topic_tables(sql: &dyn SqlAccess) -> Result<(), RuntimeError> {
    let dialect = sql.dialect();
    let present = sql
        .reader()
        .await
        .map_err(RuntimeError::Storage)?
        .query_scalar(queries::labeled_statement(
            Query::TopicSchemaPresent,
            dialect,
            "comm_topic_schema_present",
            vec![],
        ))
        .await
        .map_err(RuntimeError::Storage)?;
    if matches!(present, Some(SqlValue::Integer(3))) {
        return Ok(());
    }
    match dialect {
        SqlDialect::Sqlite => {
            let mut writer = sql.writer().await.map_err(RuntimeError::Storage)?;
            for create in [
                crate::vocab::COMM_TOPIC_SCHEMA_STMT,
                crate::vocab::COMM_TOPIC_MEMBER_SCHEMA_STMT,
                crate::vocab::COMM_TOPIC_MEMBER_CURRENT_INDEX_STMT,
            ] {
                writer
                    .execute_script(create.to_string())
                    .await
                    .map_err(RuntimeError::Storage)?;
            }
            Ok(())
        }
        SqlDialect::Postgres => Err(RuntimeError::Storage(StorageError::Unsupported {
            capability: StorageCapability::Sql,
            operation: "comm_topics_missing_migration".into(),
            message: "missing Postgres pack migration: comm 004 topics; apply the comm pack \
                      migrations before calling this operation"
                .into(),
        })),
    }
}

/// The topic `id` names in the caller's namespace. A value that parses as a UUID is resolved as a
/// topic id only; any other value is resolved as a slug.
async fn load_topic(
    sql: &dyn SqlAccess,
    token: &NamespaceToken,
    id: &str,
) -> Result<Option<Topic>, RuntimeError> {
    let dialect = sql.dialect();
    let namespace = token.namespace().as_str();
    let id = id.trim();
    let query = match id.parse::<Uuid>() {
        Ok(uuid) => queries::labeled_statement(
            Query::TopicSelectById,
            dialect,
            "comm_topic_select_by_id",
            vec![text(namespace), text(&uuid.as_hyphenated().to_string())],
        ),
        Err(_) => queries::labeled_statement(
            Query::TopicSelectBySlug,
            dialect,
            "comm_topic_select_by_slug",
            vec![text(namespace), text(id)],
        ),
    };
    let mut reader = sql.reader().await.map_err(RuntimeError::Storage)?;
    let row = reader
        .query_row(query)
        .await
        .map_err(RuntimeError::Storage)?;
    row.as_ref().map(Topic::from_row).transpose()
}

/// The id and title of the topic `slug` names in `namespace`, for a channel that addresses a
/// topic by slug rather than as a participant. `None` when no topic of that slug was opened there.
pub(crate) async fn topic_ref_by_slug_with_sql(
    sql: &dyn SqlAccess,
    namespace: &str,
    slug: &str,
) -> Result<Option<(String, String)>, RuntimeError> {
    ensure_topic_tables(sql).await?;
    let dialect = sql.dialect();
    let mut reader = sql.reader().await.map_err(RuntimeError::Storage)?;
    let row = reader
        .query_row(queries::labeled_statement(
            Query::TopicSelectBySlug,
            dialect,
            "comm_topic_select_by_slug",
            vec![text(namespace), text(slug)],
        ))
        .await
        .map_err(RuntimeError::Storage)?;
    Ok(row
        .as_ref()
        .map(Topic::from_row)
        .transpose()?
        .map(|topic| (topic.id, topic.title)))
}

/// Whether `actor` is a current participant of the topic `topic_id`. A participant who left is
/// not, and an id that names no topic has none.
pub(crate) async fn topic_has_participant_with_sql(
    sql: &dyn SqlAccess,
    topic_id: &str,
    actor: &str,
) -> Result<bool, RuntimeError> {
    ensure_topic_tables(sql).await?;
    Ok(load_members(sql, topic_id)
        .await?
        .iter()
        .any(|member| member == actor))
}

async fn load_members(sql: &dyn SqlAccess, topic_id: &str) -> Result<Vec<String>, RuntimeError> {
    let dialect = sql.dialect();
    let mut reader = sql.reader().await.map_err(RuntimeError::Storage)?;
    let rows = reader
        .query_all(queries::labeled_statement(
            Query::TopicMembersSelect,
            dialect,
            "comm_topic_members_select",
            vec![text(topic_id)],
        ))
        .await
        .map_err(RuntimeError::Storage)?;
    rows.iter()
        .map(|row| column(row.text("actor")).map(str::to_owned))
        .collect()
}

/// The topic `id` names and its current participants, for a caller that is one of them. Anyone
/// else receives the `not_found` an id that names nothing receives.
///
/// The topic row is read before the member rows. A membership change that commits between the two
/// reads moves `member_revision` past the value read here, so the write's compare refuses and the
/// verb reads again: a post never commits against a member list older than the revision it holds.
#[cfg(test)]
async fn participant_view(
    runtime: &KhiveRuntime,
    token: &NamespaceToken,
    verb: &str,
    id: &str,
) -> Result<(Topic, Vec<String>), RuntimeError> {
    participant_view_with_sql(runtime.sql().as_ref(), token, verb, id).await
}

async fn participant_view_with_sql(
    sql: &dyn SqlAccess,
    token: &NamespaceToken,
    verb: &str,
    id: &str,
) -> Result<(Topic, Vec<String>), RuntimeError> {
    let not_found = || RuntimeError::NotFound(format!("{verb}: topic {:?} not found", id.trim()));
    let topic = load_topic(sql, token, id).await?.ok_or_else(not_found)?;
    let members = load_members(sql, &topic.id).await?;
    if !members.iter().any(|actor| *actor == token.actor().id) {
        return Err(not_found());
    }
    Ok((topic, members))
}

fn validate_slug(slug: &str) -> Result<(), RuntimeError> {
    let bytes = slug.as_bytes();
    let shaped = (1..=64).contains(&bytes.len())
        && bytes.iter().enumerate().all(|(index, byte)| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || (index > 0 && *byte == b'-')
        });
    if !shaped {
        return Err(RuntimeError::InvalidInput(
            "topic_open: `slug` must match ^[a-z0-9][a-z0-9-]{0,63}$".into(),
        ));
    }
    if slug.parse::<Uuid>().is_ok() {
        return Err(RuntimeError::InvalidInput(
            "topic_open: `slug` parses as a UUID, and an `id` that parses as a UUID is read as a \
             topic id, so the topic could not be named by this slug"
                .into(),
        ));
    }
    if bytes.len() >= 8 && bytes.iter().all(u8::is_ascii_hexdigit) {
        return Err(RuntimeError::InvalidInput(
            "topic_open: `slug` is 8 or more hex digits alone, and `comm.thread` reads such an \
             `id` as a message id prefix, so the topic would hide that message's conversation"
                .into(),
        ));
    }
    Ok(())
}

fn validate_title(title: &str) -> Result<(), RuntimeError> {
    use unicode_general_category::{get_general_category, GeneralCategory};
    if title.trim().is_empty() || title.chars().count() > MAX_TITLE_CHARS {
        return Err(RuntimeError::InvalidInput(format!(
            "topic_open: `title` must hold 1 to {MAX_TITLE_CHARS} characters and not only \
             whitespace"
        )));
    }
    if let Some(found) = title.chars().find(|c| {
        matches!(
            get_general_category(*c),
            GeneralCategory::Control
                | GeneralCategory::Format
                | GeneralCategory::LineSeparator
                | GeneralCategory::ParagraphSeparator
        )
    }) {
        return Err(RuntimeError::InvalidInput(format!(
            "topic_open: `title` holds U+{:04X}, a control, format or separator character",
            u32::from(found)
        )));
    }
    Ok(())
}

fn validate_content(verb: &str, content: &str) -> Result<(), RuntimeError> {
    if content.trim().is_empty() {
        return Err(RuntimeError::InvalidInput(format!(
            "{verb}: `content` must not be empty"
        )));
    }
    Ok(())
}

fn validate_tag(verb: &str, tag: Option<&str>) -> Result<(), RuntimeError> {
    match tag {
        Some(tag) if !TAGS.contains(&tag) => Err(RuntimeError::InvalidInput(format!(
            "{verb}: `tag` must be one of decision, question or ask"
        ))),
        _ => Ok(()),
    }
}

/// One participant label, trimmed. A label that names a transport (an email address, a channel or
/// node route, a host-registered address kind) is refused: topics do not cross deployments.
fn participant_label(
    runtime: &KhiveRuntime,
    verb: &str,
    field: &str,
    raw: &str,
) -> Result<String, RuntimeError> {
    validate_actor_label(verb, raw, field)?;
    let label = raw.trim();
    let builtin_transport = label
        .split_once(':')
        .and_then(|(kind, _)| khive_runtime::channel_send::builtin_address_prefix(kind))
        .is_some_and(|prefix| matches!(prefix, "khive1:" | "email:" | "telegram:"));
    let routed = !matches!(
        runtime.config().channel_send_routes.resolve(label),
        Ok(None)
    );
    if builtin_transport || routed || label.contains('@') {
        return Err(refused(
            KhiveError::invalid_input(format!(
                "{verb}: `{field}` entry {label:?} names a transport address; a topic's \
                 participants are local actors"
            )),
            "topic_participant_not_local",
        ));
    }
    if label
        .as_bytes()
        .get(..6)
        .is_some_and(|head| head.eq_ignore_ascii_case(b"topic:"))
    {
        return Err(RuntimeError::InvalidInput(format!(
            "{verb}: `{field}` entry {label:?} names a topic, not an actor"
        )));
    }
    Ok(label.to_owned())
}

/// The distinct labels of one list. A label listed twice counts once toward the limit.
fn label_set(
    runtime: &KhiveRuntime,
    verb: &str,
    field: &str,
    raw: &[String],
) -> Result<BTreeSet<String>, RuntimeError> {
    let labels = raw
        .iter()
        .map(|label| participant_label(runtime, verb, field, label))
        .collect::<Result<BTreeSet<_>, _>>()?;
    if labels.len() > MAX_LABELS {
        return Err(RuntimeError::InvalidInput(format!(
            "{verb}: `{field}` takes at most {MAX_LABELS} distinct labels"
        )));
    }
    Ok(labels)
}

/// Where a post goes and what it is called.
struct PostShape<'a> {
    topic_id: &'a str,
    slug: &'a str,
    number: i64,
    tag: Option<&'a str>,
    cites: Option<&'a [i64]>,
}

/// The notes of one post: the outbound copy, which is the post's canonical copy, and one inbound
/// copy for each other current participant.
struct PostDraft {
    outbound_id: Uuid,
    recipients: Vec<(Uuid, String)>,
    subject: String,
    sent_at: String,
    outbound: Value,
    inbound: Vec<Value>,
}

fn draft_post(
    token: &NamespaceToken,
    outbound_id: Uuid,
    shape: &PostShape<'_>,
    participants: &[String],
    identity: Option<&MessageIdentity>,
) -> PostDraft {
    let caller = token.actor().id.as_str();
    let namespace = token.namespace().as_str();
    let recipients: Vec<(Uuid, String)> = participants
        .iter()
        .filter(|actor| actor.as_str() != caller)
        .map(|actor| (Uuid::new_v4(), actor.clone()))
        .collect();
    let subject = match shape.tag {
        Some(tag) => format!("{} #{} ({tag})", shape.slug, shape.number),
        None => format!("{} #{}", shape.slug, shape.number),
    };
    let sent_at = Utc::now().to_rfc3339();
    let mut common = json!({
        "comm_schema_version": COMM_SCHEMA_VERSION,
        "from": namespace,
        "to": namespace,
        "subject": subject,
        "thread_id": shape.topic_id,
        "read": false,
        "sent_at": sent_at,
        "from_actor": caller,
        "topic": {"id": shape.topic_id, "slug": shape.slug, "number": shape.number},
    });
    if let Some(tag) = shape.tag {
        common["tag"] = json!(tag);
    }
    if let Some(cites) = shape.cites {
        common["cites"] = json!(cites);
    }
    if let Some(process) = token.process_ref() {
        common["sent_by_process"] = json!(process);
    }
    if let Some(identity) = identity {
        common["idempotency_key"] = json!(identity.key);
    }
    let mut outbound = common.clone();
    outbound["direction"] = json!("outbound");
    outbound["to_actor"] = json!(format!("topic:{}", shape.topic_id));
    outbound["inbound_refs"] = json!(recipients
        .iter()
        .map(|(id, _)| id.to_string())
        .collect::<Vec<_>>());
    if let Some(identity) = identity {
        outbound["idempotency_request"] = identity.request.clone();
    }
    let inbound = recipients
        .iter()
        .map(|(_, actor)| {
            let mut copy = common.clone();
            copy["direction"] = json!("inbound");
            copy["to_actor"] = json!(actor);
            copy["outbound_ref"] = json!(outbound_id.to_string());
            copy
        })
        .collect();
    PostDraft {
        outbound_id,
        recipients,
        subject,
        sent_at,
        outbound,
        inbound,
    }
}

enum Committed {
    Created(EmbeddingTruncationReport),
    /// A concurrent write under the same caller key committed first.
    Existing(Uuid),
}

/// Write every copy of a post, its attachment rows and `extra` in one unit. Each extra statement
/// must change exactly one row, or nothing is left behind.
async fn commit_post(
    runtime: &KhiveRuntime,
    token: &NamespaceToken,
    draft: &PostDraft,
    content: &str,
    attachments: &[NewAttachment],
    identity: Option<&MessageIdentity>,
    extra: Vec<SqlStatement>,
) -> Result<Committed, RuntimeError> {
    let mut specs = Vec::with_capacity(draft.inbound.len() + 1);
    specs.push(AtomicNoteSpec {
        token,
        id: Some(draft.outbound_id),
        kind: "message",
        name: Some(&draft.subject),
        content,
        properties: Some(draft.outbound.clone()),
    });
    for ((id, _), properties) in draft.recipients.iter().zip(&draft.inbound) {
        specs.push(AtomicNoteSpec {
            token,
            id: Some(*id),
            kind: "message",
            name: Some(&draft.subject),
            content,
            properties: Some(properties.clone()),
        });
    }
    match identity {
        Some(identity) => {
            match create_keyed_message_pair_with_extra_statements(
                runtime,
                specs,
                &identity.physical_key(token),
                attachments,
                extra,
            )
            .await?
            {
                KeyedMessageWrite::Created {
                    embedding_truncation,
                    ..
                } => Ok(Committed::Created(embedding_truncation)),
                KeyedMessageWrite::Existing(holder) => Ok(Committed::Existing(holder)),
            }
        }
        None => khive_runtime::atomic_message::create_notes_atomic_with_extra_statements(
            runtime,
            specs,
            attachments,
            extra,
        )
        .await
        .map(|(_, report)| Committed::Created(report)),
    }
}

/// Whether a failed write is one the atomic writer rolled back. Only such a failure is read again
/// for a lost compare: a storage error can leave the outcome unknown, and a retry after an unknown
/// outcome could write the post twice.
fn rolled_back(error: &RuntimeError) -> bool {
    matches!(error, RuntimeError::Internal(message) if message.contains("rolled back"))
}

fn post_response(
    outbound_id: Uuid,
    topic_id: &str,
    slug: &str,
    number: i64,
    subject: &str,
    sent_at: &str,
    delivered_to: Vec<String>,
) -> Value {
    json!({
        "id": short_id(outbound_id),
        "full_id": outbound_id.as_hyphenated().to_string(),
        "topic_id": topic_id,
        "slug": slug,
        "thread_id": topic_id,
        "number": number,
        "subject": subject,
        "sent_at": sent_at,
        "delivered_to": delivered_to,
    })
}

/// The post a caller key already holds, reported as its first response reported it. The outbound
/// copy must carry the same request and every recipient copy it lists must be live and point back
/// at it; anything else is the key conflict `comm.send` reports.
async fn replay_post(
    runtime: &KhiveRuntime,
    token: &NamespaceToken,
    identity: &MessageIdentity,
    holder: Uuid,
) -> Result<Value, RuntimeError> {
    let conflict = || identity.conflict(holder);
    let store = runtime.notes_async(token).await?;
    let outbound = store.get_note(holder).await?.ok_or_else(conflict)?;
    let props = outbound.properties.as_ref().ok_or_else(conflict)?;
    let physical = identity.physical_key(token);
    let intact = outbound.namespace == token.namespace().as_str()
        && outbound.kind == "message"
        && outbound.deleted_at.is_none()
        && outbound.key.as_deref() == Some(physical.as_str())
        && props["direction"] == "outbound"
        && props["from_actor"] == token.actor().id
        && props["idempotency_request"] == identity.request;
    let topic = &props["topic"];
    let (true, Some(topic_id), Some(slug), Some(number)) = (
        intact,
        topic["id"].as_str(),
        topic["slug"].as_str(),
        topic["number"].as_i64(),
    ) else {
        return Err(conflict());
    };
    let refs = props["inbound_refs"]
        .as_array()
        .ok_or_else(conflict)?
        .iter()
        .map(|id| id.as_str().and_then(|id| id.parse::<Uuid>().ok()))
        .collect::<Option<Vec<_>>>()
        .ok_or_else(conflict)?;
    let copies = if refs.is_empty() {
        Vec::new()
    } else {
        store.get_notes_batch(&refs).await?
    };
    let mut delivered_to = Vec::with_capacity(refs.len());
    for id in &refs {
        let copy = copies
            .iter()
            .find(|note| note.id == *id && note.kind == "message" && note.deleted_at.is_none())
            .and_then(|note| note.properties.as_ref())
            .filter(|copy| {
                copy["direction"] == "inbound" && copy["outbound_ref"] == holder.to_string()
            })
            .ok_or_else(conflict)?;
        delivered_to.push(copy["to_actor"].as_str().ok_or_else(conflict)?.to_owned());
    }
    let mut response = post_response(
        holder,
        topic_id,
        slug,
        number,
        props["subject"].as_str().unwrap_or_default(),
        props["sent_at"].as_str().unwrap_or_default(),
        delivered_to,
    );
    response["idempotency_key"] = json!(identity.key);
    response["replayed"] = json!(true);
    Ok(response)
}

/// The replay of a keyed `comm.topic_open`: the opening post, with the title and the participants
/// it was opened with. A key held by a post fails the request comparison in [`replay_post`].
async fn replay_open(
    runtime: &KhiveRuntime,
    token: &NamespaceToken,
    identity: &MessageIdentity,
    holder: Uuid,
) -> Result<Value, RuntimeError> {
    let mut response = replay_post(runtime, token, identity, holder).await?;
    let mut participants = vec![json!(token.actor().id)];
    participants.extend(
        response["delivered_to"]
            .as_array()
            .cloned()
            .unwrap_or_default(),
    );
    response["title"] = identity.request["title"].clone();
    response["participants"] = Value::Array(participants);
    Ok(response)
}

fn annotate_fresh(
    response: &mut Value,
    identity: Option<&MessageIdentity>,
    report: &EmbeddingTruncationReport,
) {
    if let Some(identity) = identity {
        response["idempotency_key"] = json!(identity.key);
        response["replayed"] = json!(false);
    }
    add_embedding_truncation_warning(response, report);
}

/// `comm.topic_open` — create a topic and write post 1 from the caller, in one unit.
pub(crate) async fn handle_topic_open_with_sql(
    runtime: &KhiveRuntime,
    sql: &dyn SqlAccess,
    inbox_signal: &InboxSignal,
    token: &NamespaceToken,
    params: Value,
) -> Result<Value, RuntimeError> {
    const VERB: &str = "topic_open";
    let p: TopicOpenParams = deser(params)?;
    validate_slug(&p.slug)?;
    validate_title(&p.title)?;
    validate_content(VERB, &p.content)?;
    validate_tag(VERB, p.tag.as_deref())?;
    let caller = token.actor().id.clone();
    let mut others = label_set(runtime, VERB, "participants", &p.participants)?;
    others.remove(&caller);
    if others.is_empty() {
        return Err(RuntimeError::InvalidInput(
            "topic_open: `participants` must name at least one actor other than the caller".into(),
        ));
    }
    if others.len() + 1 > MAX_PARTICIPANTS {
        return Err(over_cap(VERB));
    }
    ensure_topic_tables(sql).await?;
    let attachments =
        crate::file_attachments::prepare(runtime, "comm.topic_open", "topic", &p.attachments)
            .await?;
    let identity = MessageIdentity::new(p.idempotency_key.as_deref(), || {
        crate::file_attachments::identify_request(
            json!({
                "version": 1, "op": "topic_open", "slug": p.slug, "title": p.title,
                "participants": others, "content": p.content, "tag": p.tag,
            }),
            &p.attachments,
        )
    })?;
    let namespace = token.namespace().as_str();
    if let Some(identity) = identity.as_ref() {
        if let Some(holder) =
            find_keyed_message_holder(runtime, namespace, &identity.physical_key(token)).await?
        {
            return replay_open(runtime, token, identity, holder).await;
        }
    }
    let slug_taken = || {
        refused(
            KhiveError::conflict(format!(
                "topic_open: slug {:?} is already used in this namespace",
                p.slug
            )),
            "topic_slug_taken",
        )
    };
    if load_topic(sql, token, &p.slug).await?.is_some() {
        return Err(slug_taken());
    }

    // The topic id is the opening post's note id, so every post's `thread_id` names a live note.
    let root = Uuid::new_v4();
    let topic_id = root.as_hyphenated().to_string();
    let mut participants = Vec::with_capacity(others.len() + 1);
    participants.push(caller.clone());
    participants.extend(others.iter().cloned());
    let draft = draft_post(
        token,
        root,
        &PostShape {
            topic_id: &topic_id,
            slug: &p.slug,
            number: 1,
            tag: p.tag.as_deref(),
            cites: None,
        },
        &participants,
        identity.as_ref(),
    );
    let now = Utc::now().timestamp_micros();
    let unit_dialect = runtime.sql().dialect();
    let mut extra = vec![queries::labeled_statement(
        Query::TopicInsert,
        unit_dialect,
        "comm_topic_insert",
        vec![
            text(&topic_id),
            text(namespace),
            text(&p.slug),
            text(&p.title),
            text(&caller),
            SqlValue::Integer(now),
        ],
    )];
    for actor in &participants {
        // The opener's row records post 1 as its latest post.
        let last_post_number = if *actor == caller { 1 } else { 0 };
        extra.push(queries::labeled_statement(
            Query::TopicMemberInsert,
            unit_dialect,
            "comm_topic_member_insert",
            vec![
                text(&topic_id),
                text(actor),
                SqlValue::Integer(now),
                text(&caller),
                SqlValue::Integer(last_post_number),
            ],
        ));
    }
    match commit_post(
        runtime,
        token,
        &draft,
        &p.content,
        &attachments,
        identity.as_ref(),
        extra,
    )
    .await
    {
        Ok(Committed::Created(report)) => {
            inbox_signal.publish();
            let mut response = post_response(
                draft.outbound_id,
                &topic_id,
                &p.slug,
                1,
                &draft.subject,
                &draft.sent_at,
                others.into_iter().collect(),
            );
            response["title"] = json!(p.title);
            response["participants"] = json!(participants);
            annotate_fresh(&mut response, identity.as_ref(), &report);
            Ok(response)
        }
        Ok(Committed::Existing(holder)) => {
            let identity = identity.as_ref().ok_or_else(|| {
                RuntimeError::Internal("topic_open: an unkeyed write reported a key holder".into())
            })?;
            replay_open(runtime, token, identity, holder).await
        }
        // A concurrent open that took the slug first leaves this unit's topic insert changing no
        // row, so the whole unit rolls back.
        Err(error) if rolled_back(&error) && load_topic(sql, token, &p.slug).await?.is_some() => {
            Err(slug_taken())
        }
        Err(error) => Err(error),
    }
}

/// `comm.post` — write the next numbered post to every current participant.
pub(crate) async fn handle_post_with_sql(
    runtime: &KhiveRuntime,
    sql: &dyn SqlAccess,
    inbox_signal: &InboxSignal,
    token: &NamespaceToken,
    params: Value,
) -> Result<Value, RuntimeError> {
    const VERB: &str = "post";
    let p: PostParams = deser(params)?;
    validate_content(VERB, &p.content)?;
    validate_tag(VERB, p.tag.as_deref())?;
    if let Some(cites) = p.cites.as_deref() {
        if cites.is_empty() || cites.len() > MAX_CITES {
            return Err(RuntimeError::InvalidInput(format!(
                "post: `cites` lists 1 to {MAX_CITES} post numbers"
            )));
        }
        if let Some(number) = cites.iter().find(|number| **number < 1) {
            return Err(RuntimeError::InvalidInput(format!(
                "post: `cites` names {number}; post numbers start at 1"
            )));
        }
    }
    ensure_topic_tables(sql).await?;
    let (topic, members) = participant_view_with_sql(sql, token, VERB, &p.id).await?;
    let topic_id = topic.id.clone();
    let attachments =
        crate::file_attachments::prepare(runtime, "comm.post", "topic", &p.attachments).await?;
    let identity = MessageIdentity::new(p.idempotency_key.as_deref(), || {
        crate::file_attachments::identify_request(
            json!({
                "version": 1, "op": "post", "topic_id": topic_id, "content": p.content,
                "tag": p.tag, "cites": p.cites,
            }),
            &p.attachments,
        )
    })?;
    if let Some(identity) = identity.as_ref() {
        if let Some(holder) = find_keyed_message_holder(
            runtime,
            token.namespace().as_str(),
            &identity.physical_key(token),
        )
        .await?
        {
            return replay_post(runtime, token, identity, holder).await;
        }
    }

    let mut view = Some((topic, members));
    for _ in 0..ATTEMPTS {
        let (topic, members) = match view.take() {
            Some(view) => view,
            None => participant_view_with_sql(sql, token, VERB, &topic_id).await?,
        };
        let attempt = post_once_with_sql(
            runtime,
            sql,
            inbox_signal,
            token,
            &p,
            &attachments,
            identity.as_ref(),
            topic,
            members,
        )
        .await?;
        if let PostAttempt::Posted(response) = attempt {
            return Ok(response);
        }
    }
    Err(topic_busy(VERB))
}

enum PostAttempt {
    Posted(Value),
    /// Another post or a membership change committed after `topic` was read; nothing was written.
    Moved,
}

/// One attempt of a post against the topic row and the members read for it.
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
async fn post_once(
    runtime: &KhiveRuntime,
    inbox_signal: &InboxSignal,
    token: &NamespaceToken,
    p: &PostParams,
    attachments: &[NewAttachment],
    identity: Option<&MessageIdentity>,
    topic: Topic,
    members: Vec<String>,
) -> Result<PostAttempt, RuntimeError> {
    post_once_with_sql(
        runtime,
        runtime.sql().as_ref(),
        inbox_signal,
        token,
        p,
        attachments,
        identity,
        topic,
        members,
    )
    .await
}

/// One attempt of a post against the topic row and the members read for it.
#[allow(clippy::too_many_arguments)]
async fn post_once_with_sql(
    runtime: &KhiveRuntime,
    sql: &dyn SqlAccess,
    inbox_signal: &InboxSignal,
    token: &NamespaceToken,
    p: &PostParams,
    attachments: &[NewAttachment],
    identity: Option<&MessageIdentity>,
    topic: Topic,
    members: Vec<String>,
) -> Result<PostAttempt, RuntimeError> {
    let caller = token.actor().id.clone();
    let number = topic.last_number + 1;
    if let Some(cited) = p.cites.iter().flatten().find(|cited| **cited >= number) {
        return Err(RuntimeError::InvalidInput(format!(
            "post: `cites` names {cited}, which is not lower than this post's number \
                 {number}"
        )));
    }
    let draft = draft_post(
        token,
        Uuid::new_v4(),
        &PostShape {
            topic_id: &topic.id,
            slug: &topic.slug,
            number,
            tag: p.tag.as_deref(),
            cites: p.cites.as_deref(),
        },
        &members,
        identity,
    );
    // Both must change exactly one row: the first fails when another post or a membership
    // change committed since the read, the second when the caller is no longer a participant.
    let unit_dialect = runtime.sql().dialect();
    let extra = vec![
        queries::labeled_statement(
            Query::TopicAdvance,
            unit_dialect,
            "comm_topic_advance",
            vec![
                text(&topic.id),
                SqlValue::Integer(topic.last_number),
                SqlValue::Integer(topic.member_revision),
            ],
        ),
        queries::labeled_statement(
            Query::TopicMemberPosted,
            unit_dialect,
            "comm_topic_member_posted",
            vec![text(&topic.id), text(&caller), SqlValue::Integer(number)],
        ),
    ];
    match commit_post(
        runtime,
        token,
        &draft,
        &p.content,
        attachments,
        identity,
        extra,
    )
    .await
    {
        Ok(Committed::Created(report)) => {
            inbox_signal.publish();
            let mut response = post_response(
                draft.outbound_id,
                &topic.id,
                &topic.slug,
                number,
                &draft.subject,
                &draft.sent_at,
                draft
                    .recipients
                    .iter()
                    .map(|(_, actor)| actor.clone())
                    .collect(),
            );
            annotate_fresh(&mut response, identity, &report);
            Ok(PostAttempt::Posted(response))
        }
        Ok(Committed::Existing(holder)) => {
            let identity = identity.ok_or_else(|| {
                RuntimeError::Internal("post: an unkeyed write reported a key holder".into())
            })?;
            Ok(PostAttempt::Posted(
                replay_post(runtime, token, identity, holder).await?,
            ))
        }
        Err(error) if rolled_back(&error) => {
            let moved = load_topic(sql, token, &topic.id).await?.is_some_and(|now| {
                now.last_number != topic.last_number || now.member_revision != topic.member_revision
            });
            if moved {
                Ok(PostAttempt::Moved)
            } else {
                Err(error)
            }
        }
        Err(error) => Err(error),
    }
}

/// Move `member_revision` and change the member rows in one transaction. `false` when another
/// change moved the revision first: nothing was written and the caller reads again.
async fn commit_membership_change(
    sql: &dyn SqlAccess,
    revise: SqlStatement,
    changes: Vec<SqlStatement>,
) -> Result<bool, RuntimeError> {
    let outcome = sql
        .atomic_unit(Box::new(move |writer| {
            Box::pin(async move {
                if writer.execute(revise).await? == 0 {
                    return Ok(Box::new(false) as Box<dyn Any + Send>);
                }
                for change in changes {
                    if writer.execute(change).await? != 1 {
                        return Err(StorageError::InvalidInput {
                            capability: StorageCapability::Sql,
                            operation: "comm.topic_members".into(),
                            message: "a member change must affect exactly one row".into(),
                        });
                    }
                }
                Ok(Box::new(true) as Box<dyn Any + Send>)
            })
        }))
        .await
        .map_err(RuntimeError::Storage)?;
    outcome
        .downcast::<bool>()
        .map(|committed| *committed)
        .map_err(|_| {
            RuntimeError::Internal("comm.topic_members: invalid transaction outcome".into())
        })
}

/// `comm.topic_members` — add and remove participants under the compare on `member_revision`.
pub(crate) async fn handle_topic_members_with_sql(
    runtime: &KhiveRuntime,
    sql: &dyn SqlAccess,
    token: &NamespaceToken,
    params: Value,
) -> Result<Value, RuntimeError> {
    const VERB: &str = "topic_members";
    let p: TopicMembersParams = deser(params)?;
    let add = label_set(runtime, VERB, "add", &p.add)?;
    let remove = label_set(runtime, VERB, "remove", &p.remove)?;
    if add.is_empty() && remove.is_empty() {
        return Err(RuntimeError::InvalidInput(
            "topic_members: name at least one actor in `add` or `remove`".into(),
        ));
    }
    if let Some(actor) = add.intersection(&remove).next() {
        return Err(RuntimeError::InvalidInput(format!(
            "topic_members: {actor:?} is listed in both `add` and `remove`"
        )));
    }
    ensure_topic_tables(sql).await?;
    let dialect = sql.dialect();
    let caller = token.actor().id.clone();
    let mut id = p.id.clone();
    for _ in 0..ATTEMPTS {
        let (topic, members) = participant_view_with_sql(sql, token, VERB, &id).await?;
        id.clone_from(&topic.id);
        if remove.contains(&topic.opened_by) {
            return Err(refused(
                KhiveError::invalid_input(
                    "topic_members: the opener of a topic stays its participant",
                ),
                "topic_opener_stays",
            ));
        }
        let current: BTreeSet<&String> = members.iter().collect();
        let added: Vec<String> = add
            .iter()
            .filter(|actor| !current.contains(actor))
            .cloned()
            .collect();
        let removed: Vec<String> = remove
            .iter()
            .filter(|actor| current.contains(actor))
            .cloned()
            .collect();
        if caller != topic.opened_by && removed.iter().any(|actor| *actor != caller) {
            return Err(RuntimeError::permission_denied(
                "comm.topic_members",
                "only the opener of a topic may remove another participant",
            ));
        }
        let unchanged: Vec<String> = add
            .iter()
            .filter(|actor| current.contains(actor))
            .chain(remove.iter().filter(|actor| !current.contains(actor)))
            .cloned()
            .collect();
        let after: Vec<String> = members
            .iter()
            .filter(|actor| !removed.contains(actor))
            .chain(added.iter())
            .cloned()
            .collect();
        if after.len() > MAX_PARTICIPANTS {
            return Err(over_cap(VERB));
        }
        let mut revision = topic.member_revision;
        if !added.is_empty() || !removed.is_empty() {
            let now = Utc::now().timestamp_micros();
            let mut changes = Vec::with_capacity(added.len() + removed.len());
            for actor in &added {
                changes.push(queries::labeled_statement(
                    Query::TopicMemberInsert,
                    dialect,
                    "comm_topic_member_insert",
                    vec![
                        text(&topic.id),
                        text(actor),
                        SqlValue::Integer(now),
                        text(&caller),
                        SqlValue::Integer(0),
                    ],
                ));
            }
            for actor in &removed {
                changes.push(queries::labeled_statement(
                    Query::TopicMemberLeave,
                    dialect,
                    "comm_topic_member_leave",
                    vec![
                        text(&topic.id),
                        text(actor),
                        SqlValue::Integer(now),
                        text(&caller),
                    ],
                ));
            }
            let revise = queries::labeled_statement(
                Query::TopicRevise,
                dialect,
                "comm_topic_revise",
                vec![text(&topic.id), SqlValue::Integer(topic.member_revision)],
            );
            if !commit_membership_change(sql, revise, changes).await? {
                continue;
            }
            revision += 1;
        }
        return Ok(json!({
            "topic_id": topic.id,
            "slug": topic.slug,
            "title": topic.title,
            "participants": after,
            "added": added,
            "removed": removed,
            "unchanged": unchanged,
            "member_revision": revision,
        }));
    }
    Err(topic_busy(VERB))
}

#[path = "topic_read.rs"]
mod read;
pub(crate) use read::{handle_topics_with_sql, topic_thread_with_sql};

#[cfg(test)]
#[path = "topic_tests.rs"]
mod tests;
