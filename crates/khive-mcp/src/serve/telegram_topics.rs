//! The store behind the Telegram channel's forum topic bindings (ADR-056, amendment 2026-12-01,
//! decision 8): the comm pack's binding table, in the namespace inbound Telegram messages are
//! written to, with the comm topics of that namespace supplying titles and threads.

use async_trait::async_trait;
use khive_channel::ChannelError;
use khive_channel_telegram::{CommTopicView, TopicBindings, TopicRoute};
use khive_pack_comm::channel_topic::{
    bind_channel_topic, channel_topic_for_thread, channel_topic_thread, comm_topic_by_slug,
    comm_topic_has_participant, ChannelChat,
};
use khive_runtime::{KhiveRuntime, RuntimeError};

const CHANNEL_KIND: &str = "telegram";

/// Topic bindings kept in the comm runtime's storage.
pub(super) struct CommTopicBindings {
    runtime: KhiveRuntime,
    namespace: String,
}

impl CommTopicBindings {
    pub(super) fn new(runtime: KhiveRuntime, namespace: String) -> Self {
        Self { runtime, namespace }
    }

    fn chat(&self, chat_id: i64) -> ChannelChat<'_> {
        ChannelChat {
            namespace: &self.namespace,
            channel_kind: CHANNEL_KIND,
            chat_id,
        }
    }
}

/// A refused binding (a thread already bound to another slug of the chat) is permanent, so the
/// note is not retried into a new topic on every pass. Any other store failure is transient: the
/// outbound note stays pending, or the inbound batch is held, and the next pass tries again.
fn store_error(error: RuntimeError) -> ChannelError {
    match error {
        RuntimeError::InvalidInput(message) => {
            ChannelError::PermanentTransport(format!("telegram topic binding: {message}"))
        }
        other => ChannelError::Transport(format!("telegram topic bindings: {other}")),
    }
}

#[async_trait]
impl TopicBindings for CommTopicBindings {
    async fn thread_for(
        &self,
        chat_id: i64,
        topic_slug: &str,
    ) -> Result<Option<i64>, ChannelError> {
        channel_topic_thread(&self.runtime, self.chat(chat_id), topic_slug)
            .await
            .map_err(store_error)
    }

    async fn comm_topic(
        &self,
        topic_slug: &str,
        actor: &str,
    ) -> Result<Option<CommTopicView>, ChannelError> {
        let Some(topic) = comm_topic_by_slug(&self.runtime, &self.namespace, topic_slug)
            .await
            .map_err(store_error)?
        else {
            return Ok(None);
        };
        let actor_is_participant = comm_topic_has_participant(&self.runtime, &topic.id, actor)
            .await
            .map_err(store_error)?;
        Ok(Some(CommTopicView {
            title: topic.title,
            actor_is_participant,
        }))
    }

    async fn bind(
        &self,
        chat_id: i64,
        topic_slug: &str,
        message_thread_id: i64,
        bound_by: &str,
    ) -> Result<i64, ChannelError> {
        bind_channel_topic(
            &self.runtime,
            self.chat(chat_id),
            topic_slug,
            message_thread_id,
            bound_by,
        )
        .await
        .map_err(store_error)
    }

    async fn route_for_thread(
        &self,
        chat_id: i64,
        message_thread_id: i64,
    ) -> Result<Option<TopicRoute>, ChannelError> {
        let Some(binding) =
            channel_topic_for_thread(&self.runtime, self.chat(chat_id), message_thread_id)
                .await
                .map_err(store_error)?
        else {
            return Ok(None);
        };
        let Some(topic) = comm_topic_by_slug(&self.runtime, &self.namespace, &binding.topic_slug)
            .await
            .map_err(store_error)?
        else {
            return Ok(Some(TopicRoute {
                bound_by: binding.bound_by,
                thread_id: None,
            }));
        };
        // The binder may have bound the slug before this comm topic was opened, or have left it
        // since: a message in the topic reaches it only while it is a current participant.
        if !comm_topic_has_participant(&self.runtime, &topic.id, &binding.bound_by)
            .await
            .map_err(store_error)?
        {
            tracing::warn!(target: "khive_mcp::serve", topic_slug = %binding.topic_slug,
                "telegram topic bound by an actor outside its comm topic; routing as unbound");
            return Ok(None);
        }
        Ok(Some(TopicRoute {
            bound_by: binding.bound_by,
            thread_id: Some(topic.id),
        }))
    }
}
