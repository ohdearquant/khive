//! The two reads of a forum topic (ADR-040, forum topics amendment): `comm.thread` on a topic,
//! which returns every post in number order, and `comm.topics`, the sweep over the caller's
//! topics. A post's outbound copy is its canonical copy; the caller's read state is taken from
//! the caller's own inbound copy.

use std::collections::HashSet;

use serde_json::{json, Value};
use uuid::Uuid;

use khive_runtime::{KhiveRuntime, NamespaceToken, RuntimeError};
use khive_storage::note::{FilterOp, Note, NoteFilter, PropertyFilter, SortDir};
use khive_storage::types::{PageRequest, SqlValue};
use khive_storage::SqlAccess;
use khive_types::KhiveError;

use crate::message::{note_to_message_json, project_message_json};
use crate::params::{deser, ThreadParams, TopicsParams};
use crate::queries::{self, Query};

use super::{
    column, load_topic, participant_view_with_sql, refused, text, thread_is_topic, validate_tag,
};

/// Properties only the outbound copy carries: the request a keyed write holds and the ids of the
/// other participants' copies. A reader that did not write the post sees what its inbound copy
/// would show.
const WRITER_ONLY_PROPERTIES: [&str; 2] = ["idempotency_request", "inbound_refs"];
const SWEEP_LIMIT_DEFAULT: u32 = 20;
const SWEEP_LIMIT_MAX: u32 = 200;

fn filter(json_path: &str, op: FilterOp, value: SqlValue) -> PropertyFilter {
    PropertyFilter {
        json_path: json_path.to_string(),
        op,
        value,
    }
}

/// Whether the `comm_topic_member` table exists; only that table is checked. A store where no topic
/// was ever opened, and whose comm schema plan was not applied, has none, and so has no topic to
/// read.
async fn topic_table_present(sql: &dyn SqlAccess) -> Result<bool, RuntimeError> {
    let dialect = sql.dialect();
    let mut reader = sql.reader().await.map_err(RuntimeError::Storage)?;
    let row = reader
        .query_row(queries::labeled_statement(
            Query::TopicTablePresent,
            dialect,
            "comm_topic_table_present",
            vec![],
        ))
        .await
        .map_err(RuntimeError::Storage)?;
    match row {
        Some(row) => Ok(column(row.i64("present"))? > 0),
        None => Ok(false),
    }
}

/// The id of the topic `id` names in the caller's namespace, or `None` when it names none. A full
/// UUID is matched against the posts, which carry the topic id as both `thread_id` and `topic.id`;
/// any other value is matched as a slug.
async fn topic_named(
    runtime: &KhiveRuntime,
    sql: &dyn SqlAccess,
    token: &NamespaceToken,
    id: &str,
) -> Result<Option<String>, RuntimeError> {
    let id = id.trim();
    match id.parse::<Uuid>() {
        Ok(uuid) => {
            let canonical = uuid.as_hyphenated().to_string();
            Ok(thread_is_topic(runtime, token, &canonical)
                .await?
                .then_some(canonical))
        }
        Err(_) if topic_table_present(sql).await? => {
            Ok(load_topic(sql, token, id).await?.map(|topic| topic.id))
        }
        Err(_) => Ok(None),
    }
}

/// The outbound copies of posts in one topic, in number order. `number_above` keeps posts numbered
/// above it; `not_from` drops posts written by that actor; `tag` keeps posts carrying that tag.
async fn posts(
    runtime: &KhiveRuntime,
    token: &NamespaceToken,
    topic_id: &str,
    number_above: i64,
    not_from: Option<&str>,
    tag: Option<&str>,
    limit: u32,
) -> Result<Vec<Note>, RuntimeError> {
    let mut property_filters = vec![
        filter("$.thread_id", FilterOp::Eq, text(topic_id)),
        filter("$.topic.id", FilterOp::Eq, text(topic_id)),
        filter("$.direction", FilterOp::Eq, text("outbound")),
        filter(
            "$.topic.number",
            FilterOp::Gt,
            SqlValue::Integer(number_above),
        ),
    ];
    if let Some(actor) = not_from {
        property_filters.push(filter("$.from_actor", FilterOp::Ne, text(actor)));
    }
    if let Some(tag) = tag {
        property_filters.push(filter("$.tag", FilterOp::Eq, text(tag)));
    }
    let page = runtime
        .notes_async(token)
        .await?
        .query_notes_filtered_count_free(
            token.namespace().as_str(),
            &NoteFilter {
                kind: Some("message".to_string()),
                property_filters,
                order_by: Some(("$.topic.number".to_string(), SortDir::Asc)),
                ..Default::default()
            },
            PageRequest { limit, offset: 0 },
        )
        .await?;
    Ok(page.items)
}

/// The outbound ids, among `posts`, whose inbound copy addressed to the caller is marked read.
async fn marked_by_caller(
    runtime: &KhiveRuntime,
    token: &NamespaceToken,
    topic_id: &str,
    posts: &[Note],
) -> Result<HashSet<String>, RuntimeError> {
    let caller = token.actor().id.as_str();
    let refs: Vec<SqlValue> = posts
        .iter()
        .filter(|post| from_actor(post) != Some(caller))
        .map(|post| SqlValue::Text(post.id.as_hyphenated().to_string()))
        .collect();
    if refs.is_empty() {
        return Ok(HashSet::new());
    }
    // An actor holds at most one copy of a post: a post is delivered once, to the participants
    // current when it is written.
    let limit = u32::try_from(refs.len()).unwrap_or(u32::MAX);
    let page = runtime
        .notes_async(token)
        .await?
        .query_notes_filtered_count_free(
            token.namespace().as_str(),
            &NoteFilter {
                kind: Some("message".to_string()),
                property_filters: vec![
                    filter("$.thread_id", FilterOp::Eq, text(topic_id)),
                    filter("$.to_actor", FilterOp::Eq, text(caller)),
                    filter("$.direction", FilterOp::Eq, text("inbound")),
                    filter("$.outbound_ref", FilterOp::In(refs), SqlValue::Null),
                    filter("$.read", FilterOp::TrueOrTextTrue, SqlValue::Null),
                ],
                ..Default::default()
            },
            PageRequest { limit, offset: 0 },
        )
        .await?;
    Ok(page
        .items
        .iter()
        .filter_map(|copy| {
            copy.properties
                .as_ref()
                .and_then(|props| props.get("outbound_ref"))
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .collect())
}

fn from_actor(post: &Note) -> Option<&str> {
    post.properties
        .as_ref()
        .and_then(|props| props.get("from_actor"))
        .and_then(Value::as_str)
}

fn post_number(post: &Note) -> Option<i64> {
    post.properties
        .as_ref()
        .and_then(|props| props.get("topic"))
        .and_then(|topic| topic.get("number"))
        .and_then(Value::as_i64)
}

/// One post as the caller reads it: read when the caller wrote it or marked its own copy read.
fn render(post: &Note, caller: &str, marked: &HashSet<String>) -> Value {
    let own = from_actor(post) == Some(caller);
    let read = own || marked.contains(&post.id.as_hyphenated().to_string());
    let mut message = note_to_message_json(post);
    message["read"] = json!(read);
    if !own {
        if let Some(props) = message.get_mut("properties").and_then(Value::as_object_mut) {
            for key in WRITER_ONLY_PROPERTIES {
                props.remove(key);
            }
        }
    }
    message
}

async fn render_posts(
    runtime: &KhiveRuntime,
    token: &NamespaceToken,
    topic_id: &str,
    posts: &[Note],
) -> Result<Vec<Value>, RuntimeError> {
    let marked = marked_by_caller(runtime, token, topic_id, posts).await?;
    let caller = token.actor().id.as_str();
    let mut messages: Vec<Value> = posts
        .iter()
        .map(|post| render(post, caller, &marked))
        .collect();
    crate::file_attachments::enrich_many(runtime, messages.iter_mut().collect()).await?;
    Ok(messages)
}

/// `comm.thread` on a topic. `None` when `id` names no topic, so the caller reads the id as a
/// conversation thread. A caller that is not a current participant receives the `not_found` an id
/// that names nothing receives.
pub(crate) async fn topic_thread_with_sql(
    runtime: &KhiveRuntime,
    sql: &dyn SqlAccess,
    token: &NamespaceToken,
    p: &ThreadParams,
    delegated: bool,
) -> Result<Option<Value>, RuntimeError> {
    let Some(topic_id) = topic_named(runtime, sql, token, &p.id).await? else {
        if p.after_number.is_some() {
            return Err(RuntimeError::InvalidInput(
                "thread: `after_number` pages a forum topic; a conversation thread takes `after`"
                    .into(),
            ));
        }
        return Ok(None);
    };
    let (topic, participants) =
        match participant_view_with_sql(sql, token, "thread", &topic_id).await {
            Ok(view) => view,
            Err(RuntimeError::NotFound(_)) => {
                return Err(RuntimeError::NotFound("thread: message not found".into()));
            }
            Err(error) => return Err(error),
        };
    if delegated {
        return Err(RuntimeError::InvalidInput(
            "thread: a forum topic is read as the caller's own actor; `mailbox_actor` does not \
             apply"
                .into(),
        ));
    }
    if p.after.is_some() {
        return Err(RuntimeError::InvalidInput(
            "thread: a forum topic is paged with `after_number`, not `after`".into(),
        ));
    }
    if !matches!(p.order.as_deref(), None | Some("asc")) {
        return Err(RuntimeError::InvalidInput(
            "thread: a forum topic's posts are returned in number order; `order` takes only \
             \"asc\""
                .into(),
        ));
    }
    let after_number = p.after_number.unwrap_or(0);
    if after_number < 0 {
        return Err(RuntimeError::InvalidInput(
            "thread: `after_number` must be 0 or more".into(),
        ));
    }
    let limit = p.limit.unwrap_or(100).clamp(1, 500);
    let mut found = posts(
        runtime,
        token,
        &topic.id,
        after_number,
        None,
        None,
        limit + 1,
    )
    .await?;
    let has_more = found.len() > limit as usize;
    found.truncate(limit as usize);
    let messages = render_posts(runtime, token, &topic.id, &found).await?;
    let count = messages.len();
    let messages: Vec<Value> = messages
        .into_iter()
        .map(|message| project_message_json(message, p.fields.as_deref()))
        .collect();
    Ok(Some(json!({
        "thread_id": topic.id,
        "count": count,
        "has_more": has_more,
        "messages": messages,
        "topic": {
            "id": topic.id,
            "slug": topic.slug,
            "title": topic.title,
            "participants": participants,
            "last_number": topic.last_number,
        },
    })))
}

/// `comm.topics` — for each topic where the caller is a current participant, the posts by other
/// participants numbered above the caller's `seen_number`, oldest first. With `ack=true`, each
/// topic's `seen_number` moves to the highest number the call returned for it.
pub(crate) async fn handle_topics_with_sql(
    runtime: &KhiveRuntime,
    sql: &dyn SqlAccess,
    token: &NamespaceToken,
    params: Value,
) -> Result<Value, RuntimeError> {
    const VERB: &str = "topics";
    let p: TopicsParams = deser(params)?;
    let limit = p.limit.unwrap_or(SWEEP_LIMIT_DEFAULT);
    if !(1..=SWEEP_LIMIT_MAX).contains(&limit) {
        return Err(RuntimeError::InvalidInput(format!(
            "topics: `limit` must be 1 to {SWEEP_LIMIT_MAX}"
        )));
    }
    validate_tag(VERB, p.tag.as_deref())?;
    let ack = p.ack.unwrap_or(false);
    if ack && p.tag.is_some() {
        return Err(refused(
            KhiveError::invalid_input(
                "topics: `ack` acknowledges every post a sweep returns up to the highest, and \
                 `tag` returns only some of them; sweep without `tag` to acknowledge",
            ),
            "topic_ack_with_tag",
        ));
    }
    if !topic_table_present(sql).await? {
        return Ok(json!({"enumerated": 0, "with_posts": 0, "topics": []}));
    }
    let dialect = sql.dialect();
    let caller = token.actor().id.clone();
    let memberships = {
        let mut reader = sql.reader().await.map_err(RuntimeError::Storage)?;
        reader
            .query_all(queries::labeled_statement(
                Query::TopicSweepMemberships,
                dialect,
                "comm_topic_sweep_memberships",
                vec![text(token.namespace().as_str()), text(&caller)],
            ))
            .await
            .map_err(RuntimeError::Storage)?
    };
    let enumerated = memberships.len();
    let mut topics = Vec::new();
    for row in &memberships {
        let topic_id = column(row.text("id"))?.to_owned();
        let seen_number = column(row.i64("seen_number"))?;
        let mut found = posts(
            runtime,
            token,
            &topic_id,
            seen_number,
            Some(&caller),
            p.tag.as_deref(),
            limit + 1,
        )
        .await?;
        let has_more = found.len() > limit as usize;
        found.truncate(limit as usize);
        let Some(highest) = found.last().and_then(post_number) else {
            continue;
        };
        let messages = render_posts(runtime, token, &topic_id, &found).await?;
        if ack {
            let mut writer = sql.writer().await.map_err(RuntimeError::Storage)?;
            writer
                .execute(queries::labeled_statement(
                    Query::TopicMemberAck,
                    dialect,
                    "comm_topic_member_ack",
                    vec![text(&topic_id), text(&caller), SqlValue::Integer(highest)],
                ))
                .await
                .map_err(RuntimeError::Storage)?;
        }
        let mut entry = json!({
            "id": topic_id,
            "slug": column(row.text("slug"))?,
            "title": column(row.text("title"))?,
            "last_number": column(row.i64("last_number"))?,
            "seen_number": seen_number,
            "count": messages.len(),
            "has_more": has_more,
            "posts": messages,
        });
        if ack {
            entry["acknowledged_through"] = json!(highest);
        }
        topics.push(entry);
    }
    Ok(json!({
        "enumerated": enumerated,
        "with_posts": topics.len(),
        "topics": topics,
    }))
}
