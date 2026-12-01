use khive_runtime::{KhiveRuntime, RuntimeError};
use khive_storage::types::{SqlStatement, SqlValue};

use super::*;

const CHAT: ChannelChat<'static> = ChannelChat {
    namespace: "local",
    channel_kind: "telegram",
    chat_id: -10_042,
};

fn runtime() -> KhiveRuntime {
    KhiveRuntime::memory().expect("in-memory runtime")
}

fn invalid(result: Result<i64, RuntimeError>) -> String {
    match result {
        Err(RuntimeError::InvalidInput(message)) => message,
        other => panic!("expected an invalid-input refusal, got {other:?}"),
    }
}

#[tokio::test]
async fn a_binding_is_read_back_by_slug_and_by_thread() {
    let runtime = runtime();
    assert_eq!(
        channel_topic_thread(&runtime, CHAT, "release")
            .await
            .unwrap(),
        None
    );
    assert_eq!(
        channel_topic_for_thread(&runtime, CHAT, 7).await.unwrap(),
        None
    );

    let bound = bind_channel_topic(&runtime, CHAT, "release", 7, "lambda:a")
        .await
        .unwrap();

    assert_eq!(bound, 7);
    assert_eq!(
        channel_topic_thread(&runtime, CHAT, "release")
            .await
            .unwrap(),
        Some(7)
    );
    assert_eq!(
        channel_topic_for_thread(&runtime, CHAT, 7).await.unwrap(),
        Some(ChannelTopicBinding {
            topic_slug: "release".into(),
            bound_by: "lambda:a".into(),
        })
    );
}

/// The second caller to bind a slug is answered with the first binding's thread, and its own
/// thread stays unbound.
#[tokio::test]
async fn the_first_binding_of_a_slug_is_kept() {
    let runtime = runtime();
    bind_channel_topic(&runtime, CHAT, "release", 7, "lambda:a")
        .await
        .unwrap();

    let bound = bind_channel_topic(&runtime, CHAT, "release", 9, "lambda:b")
        .await
        .unwrap();

    assert_eq!(bound, 7);
    assert_eq!(
        channel_topic_for_thread(&runtime, CHAT, 7)
            .await
            .unwrap()
            .map(|binding| binding.bound_by),
        Some("lambda:a".to_string())
    );
    assert_eq!(
        channel_topic_for_thread(&runtime, CHAT, 9).await.unwrap(),
        None
    );
}

#[tokio::test]
async fn a_thread_bound_to_one_slug_is_refused_for_another() {
    let runtime = runtime();
    bind_channel_topic(&runtime, CHAT, "release", 7, "lambda:a")
        .await
        .unwrap();

    let message = invalid(bind_channel_topic(&runtime, CHAT, "triage", 7, "lambda:a").await);

    assert!(message.contains("already bound"), "{message}");
    assert_eq!(
        channel_topic_thread(&runtime, CHAT, "triage")
            .await
            .unwrap(),
        None
    );
}

#[tokio::test]
async fn bindings_are_kept_apart_by_chat_kind_and_namespace() {
    let runtime = runtime();
    bind_channel_topic(&runtime, CHAT, "release", 7, "lambda:a")
        .await
        .unwrap();

    for other in [
        ChannelChat {
            chat_id: -10_043,
            ..CHAT
        },
        ChannelChat {
            channel_kind: "slack",
            ..CHAT
        },
        ChannelChat {
            namespace: "tenant",
            ..CHAT
        },
    ] {
        assert_eq!(
            channel_topic_thread(&runtime, other, "release")
                .await
                .unwrap(),
            None,
            "{other:?}"
        );
        assert_eq!(
            channel_topic_for_thread(&runtime, other, 7).await.unwrap(),
            None,
            "{other:?}"
        );
        assert_eq!(
            bind_channel_topic(&runtime, other, "release", 7, "lambda:b")
                .await
                .unwrap(),
            7,
            "{other:?}"
        );
    }
}

#[tokio::test]
async fn malformed_bindings_are_refused_and_write_nothing() {
    let runtime = runtime();
    let long = "a".repeat(65);
    for (slug, thread, actor, expected) in [
        ("", 7, "lambda:a", "1 to 64 characters"),
        (long.as_str(), 7, "lambda:a", "1 to 64 characters"),
        ("release", 7, "  ", "must not be blank"),
        ("release", 0, "lambda:a", "not a transport thread id"),
        ("release", -3, "lambda:a", "not a transport thread id"),
    ] {
        let message = invalid(bind_channel_topic(&runtime, CHAT, slug, thread, actor).await);
        assert!(message.contains(expected), "{slug:?} {thread}: {message}");
    }
    let at_limit = "a".repeat(64);
    assert_eq!(
        bind_channel_topic(&runtime, CHAT, &at_limit, 7, "lambda:a")
            .await
            .unwrap(),
        7
    );
    assert_eq!(
        channel_topic_thread(&runtime, CHAT, "release")
            .await
            .unwrap(),
        None
    );
}

#[tokio::test]
async fn a_comm_topic_is_found_by_slug_in_its_own_namespace_only() {
    let runtime = runtime();
    assert_eq!(
        comm_topic_by_slug(&runtime, "local", "release")
            .await
            .unwrap(),
        None
    );
    let id = "0193a6c2-0000-7000-8000-000000000001";
    runtime
        .sql()
        .writer()
        .await
        .unwrap()
        .execute(SqlStatement {
            sql: "INSERT INTO comm_topic (id, namespace, slug, title, opened_by, opened_at, \
                  last_number, member_revision) VALUES (?1, 'local', 'release', \
                  'Release 0.25', 'lambda:a', 1, 1, 1)"
                .into(),
            params: vec![SqlValue::Text(id.into())],
            label: None,
        })
        .await
        .unwrap();

    assert_eq!(
        comm_topic_by_slug(&runtime, "local", "release")
            .await
            .unwrap(),
        Some(CommTopicRef {
            id: id.into(),
            title: "Release 0.25".into(),
        })
    );
    assert_eq!(
        comm_topic_by_slug(&runtime, "tenant", "release")
            .await
            .unwrap(),
        None
    );
}

#[tokio::test]
async fn only_a_current_participant_of_the_comm_topic_is_one() {
    let runtime = runtime();
    let id = "0193a6c2-0000-7000-8000-000000000002";
    assert!(!comm_topic_has_participant(&runtime, id, "lambda:a")
        .await
        .unwrap());
    runtime
        .sql()
        .writer()
        .await
        .unwrap()
        .execute_script(format!(
            "INSERT INTO comm_topic_member (topic_id, actor, joined_at, joined_by) \
             VALUES ('{id}', 'lambda:a', 1, 'lambda:a'); \
             INSERT INTO comm_topic_member (topic_id, actor, joined_at, joined_by, left_at, \
             left_by) VALUES ('{id}', 'lambda:c', 1, 'lambda:a', 2, 'lambda:a');"
        ))
        .await
        .unwrap();

    assert!(comm_topic_has_participant(&runtime, id, "lambda:a")
        .await
        .unwrap());
    assert!(
        !comm_topic_has_participant(&runtime, id, "lambda:c")
            .await
            .unwrap(),
        "a participant who left is not one"
    );
    assert!(!comm_topic_has_participant(&runtime, id, "lambda:b")
        .await
        .unwrap());
}
