//! Bindings between a comm topic slug and a transport's own thread in one chat (ADR-056, forum
//! topics). For Telegram the thread is a forum topic of the maintainer chat: the channel creates
//! it the first time a message is addressed to the slug, records the binding here, and an inbound
//! message posted in that forum topic is routed by the binding to the actor who caused it to be
//! created.
//!
//! A slug has at most one thread per chat and a thread carries at most one slug. When two
//! senders create a thread for the same slug at once, the first binding to commit is kept and the
//! other caller is told which thread that is.

use chrono::Utc;
use khive_runtime::{KhiveRuntime, RuntimeError};
use khive_storage::types::{SqlColumnError, SqlStatement, SqlValue};
use khive_storage::{SqlAccess, SqlDialect};

use crate::queries::{self, Query};

/// The chat a binding belongs to: the namespace the channel writes its messages in, the channel
/// kind (`telegram`) and the transport's own chat id.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChannelChat<'a> {
    pub namespace: &'a str,
    pub channel_kind: &'a str,
    pub chat_id: i64,
}

/// What one transport thread is bound to: the topic slug and the actor whose message caused the
/// thread to be created.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChannelTopicBinding {
    pub topic_slug: String,
    pub bound_by: String,
}

/// A comm topic as a channel names it: its id, which is also the id of its thread, and its
/// title.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommTopicRef {
    pub id: String,
    pub title: String,
}

fn column<T>(read: Result<T, SqlColumnError>) -> Result<T, RuntimeError> {
    read.map_err(|error| RuntimeError::Internal(format!("comm channel topic row: {error}")))
}

fn chat_params(chat: ChannelChat<'_>, last: SqlValue) -> Vec<SqlValue> {
    vec![
        SqlValue::Text(chat.namespace.to_owned()),
        SqlValue::Text(chat.channel_kind.to_owned()),
        SqlValue::Integer(chat.chat_id),
        last,
    ]
}

/// The binding table is created by the comm schema plan; creating it here as well keeps a
/// composition that has not applied the plan from failing on the first topic message. A reader
/// answers whether the table is there, so a store that has it never waits for the writer here.
async fn ensure_schema(sql: &dyn SqlAccess) -> Result<(), RuntimeError> {
    let dialect = sql.dialect();
    let present = sql
        .reader()
        .await
        .map_err(RuntimeError::Storage)?
        .query_scalar(queries::labeled_statement(
            Query::ChannelTopicSchemaPresent,
            dialect,
            "comm_channel_topic_schema_present",
            vec![],
        ))
        .await
        .map_err(RuntimeError::Storage)?;
    if matches!(present, Some(SqlValue::Integer(1))) {
        return Ok(());
    }
    let script = match dialect {
        SqlDialect::Sqlite => crate::vocab::COMM_CHANNEL_TOPIC_SCHEMA_STMT,
        SqlDialect::Postgres => crate::vocab::COMM_POSTGRES_MIGRATIONS[1].text,
    };
    sql.writer()
        .await
        .map_err(RuntimeError::Storage)?
        .execute_script(script.to_string())
        .await
        .map_err(RuntimeError::Storage)
}

fn thread_statement(dialect: SqlDialect, chat: ChannelChat<'_>, topic_slug: &str) -> SqlStatement {
    queries::labeled_statement(
        Query::ChannelTopicSelectBySlug,
        dialect,
        "comm_channel_topic_select_by_slug",
        chat_params(chat, SqlValue::Text(topic_slug.to_owned())),
    )
}

/// The transport thread bound to `topic_slug` in `chat`, if one is.
pub async fn channel_topic_thread(
    runtime: &KhiveRuntime,
    chat: ChannelChat<'_>,
    topic_slug: &str,
) -> Result<Option<i64>, RuntimeError> {
    channel_topic_thread_with_sql(runtime.sql().as_ref(), chat, topic_slug).await
}

/// The transport thread bound to `topic_slug` in `chat`, using an explicit [`SqlAccess`].
pub async fn channel_topic_thread_with_sql(
    sql: &dyn SqlAccess,
    chat: ChannelChat<'_>,
    topic_slug: &str,
) -> Result<Option<i64>, RuntimeError> {
    ensure_schema(sql).await?;
    let dialect = sql.dialect();
    let row = sql
        .reader()
        .await
        .map_err(RuntimeError::Storage)?
        .query_row(thread_statement(dialect, chat, topic_slug))
        .await
        .map_err(RuntimeError::Storage)?;
    row.map(|row| column(row.i64("message_thread_id")))
        .transpose()
}

/// The slug and the binding actor of transport thread `message_thread_id` in `chat`, if the
/// thread is bound.
pub async fn channel_topic_for_thread(
    runtime: &KhiveRuntime,
    chat: ChannelChat<'_>,
    message_thread_id: i64,
) -> Result<Option<ChannelTopicBinding>, RuntimeError> {
    channel_topic_for_thread_with_sql(runtime.sql().as_ref(), chat, message_thread_id).await
}

/// The slug and the binding actor of transport thread `message_thread_id` in `chat`, using an
/// explicit [`SqlAccess`].
pub async fn channel_topic_for_thread_with_sql(
    sql: &dyn SqlAccess,
    chat: ChannelChat<'_>,
    message_thread_id: i64,
) -> Result<Option<ChannelTopicBinding>, RuntimeError> {
    ensure_schema(sql).await?;
    let dialect = sql.dialect();
    let row = sql
        .reader()
        .await
        .map_err(RuntimeError::Storage)?
        .query_row(queries::labeled_statement(
            Query::ChannelTopicSelectByThread,
            dialect,
            "comm_channel_topic_select_by_thread",
            chat_params(chat, SqlValue::Integer(message_thread_id)),
        ))
        .await
        .map_err(RuntimeError::Storage)?;
    row.map(|row| {
        Ok(ChannelTopicBinding {
            topic_slug: column(row.text("topic_slug"))?.to_owned(),
            bound_by: column(row.text("bound_by"))?.to_owned(),
        })
    })
    .transpose()
}

/// Bind `topic_slug` to transport thread `message_thread_id` in `chat` on behalf of `bound_by`,
/// and return the thread the slug is bound to afterwards. A binding already recorded for the slug
/// is kept, so a caller that lost a race to create the thread receives the winner's thread and
/// sends there.
///
/// Refused when the slug is empty or longer than 64 characters, when `bound_by` is blank or
/// `message_thread_id` is not positive, and when the thread is already bound to another slug of
/// the same chat.
pub async fn bind_channel_topic(
    runtime: &KhiveRuntime,
    chat: ChannelChat<'_>,
    topic_slug: &str,
    message_thread_id: i64,
    bound_by: &str,
) -> Result<i64, RuntimeError> {
    bind_channel_topic_with_sql(
        runtime.sql().as_ref(),
        chat,
        topic_slug,
        message_thread_id,
        bound_by,
    )
    .await
}

/// Bind `topic_slug` to transport thread `message_thread_id` in `chat` on behalf of `bound_by`,
/// using an explicit [`SqlAccess`].
pub async fn bind_channel_topic_with_sql(
    sql: &dyn SqlAccess,
    chat: ChannelChat<'_>,
    topic_slug: &str,
    message_thread_id: i64,
    bound_by: &str,
) -> Result<i64, RuntimeError> {
    if topic_slug.is_empty() || topic_slug.chars().count() > 64 {
        return Err(RuntimeError::InvalidInput(format!(
            "channel topic binding: slug {topic_slug:?} must be 1 to 64 characters"
        )));
    }
    if bound_by.trim().is_empty() {
        return Err(RuntimeError::InvalidInput(
            "channel topic binding: the binding actor must not be blank".into(),
        ));
    }
    if message_thread_id <= 0 {
        return Err(RuntimeError::InvalidInput(format!(
            "channel topic binding: thread {message_thread_id} is not a transport thread id"
        )));
    }
    ensure_schema(sql).await?;
    let dialect = sql.dialect();
    let mut writer = sql.writer().await.map_err(RuntimeError::Storage)?;
    let mut params = chat_params(chat, SqlValue::Text(topic_slug.to_owned()));
    params.extend([
        SqlValue::Integer(message_thread_id),
        SqlValue::Text(bound_by.to_owned()),
        SqlValue::Integer(Utc::now().timestamp_micros()),
    ]);
    writer
        .execute(queries::labeled_statement(
            Query::ChannelTopicInsert,
            dialect,
            "comm_channel_topic_insert",
            params,
        ))
        .await
        .map_err(RuntimeError::Storage)?;
    let bound = writer
        .query_row(thread_statement(dialect, chat, topic_slug))
        .await
        .map_err(RuntimeError::Storage)?;
    match bound {
        Some(row) => column(row.i64("message_thread_id")),
        None => Err(RuntimeError::InvalidInput(format!(
            "channel topic binding: thread {message_thread_id} is already bound to another topic \
             of this chat"
        ))),
    }
}

/// The comm topic `slug` names in `namespace`, if one was opened there.
pub async fn comm_topic_by_slug(
    runtime: &KhiveRuntime,
    namespace: &str,
    slug: &str,
) -> Result<Option<CommTopicRef>, RuntimeError> {
    comm_topic_by_slug_with_sql(runtime.sql().as_ref(), namespace, slug).await
}

/// The comm topic `slug` names in `namespace`, using an explicit [`SqlAccess`].
pub async fn comm_topic_by_slug_with_sql(
    sql: &dyn SqlAccess,
    namespace: &str,
    slug: &str,
) -> Result<Option<CommTopicRef>, RuntimeError> {
    Ok(
        crate::handlers::topic_ref_by_slug_with_sql(sql, namespace, slug)
            .await?
            .map(|(id, title)| CommTopicRef { id, title }),
    )
}

/// Whether `actor` is a current participant of the comm topic `topic_id`. Only a participant's
/// message may cause a transport thread to be created and bound for the topic's slug.
pub async fn comm_topic_has_participant(
    runtime: &KhiveRuntime,
    topic_id: &str,
    actor: &str,
) -> Result<bool, RuntimeError> {
    comm_topic_has_participant_with_sql(runtime.sql().as_ref(), topic_id, actor).await
}

/// Whether `actor` is a current participant of the comm topic `topic_id`, using an explicit
/// [`SqlAccess`].
pub async fn comm_topic_has_participant_with_sql(
    sql: &dyn SqlAccess,
    topic_id: &str,
    actor: &str,
) -> Result<bool, RuntimeError> {
    crate::handlers::topic_has_participant_with_sql(sql, topic_id, actor).await
}

#[cfg(test)]
#[path = "channel_topic_tests.rs"]
mod tests;
