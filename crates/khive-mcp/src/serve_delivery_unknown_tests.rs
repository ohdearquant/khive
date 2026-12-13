use super::*;
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use khive_channel::{Channel, ChannelEnvelope, ChannelError};
use khive_runtime::{comm_transport::TransportStatus, Namespace, NamespaceToken};
use khive_storage::Note;
use serde_json::{json, Value};
use std::sync::Mutex;

struct Fixture {
    runtime: KhiveRuntime,
    token: NamespaceToken,
    server: crate::server::KhiveMcpServer,
}

impl Fixture {
    fn new() -> Self {
        let runtime = KhiveRuntime::memory().unwrap();
        let server = crate::server::KhiveMcpServer::with_packs(
            runtime.clone(),
            &["kg".into(), "comm".into()],
        )
        .unwrap();
        let token = runtime.authorize(Namespace::local()).unwrap();
        Self {
            runtime,
            token,
            server,
        }
    }

    async fn seed(&self, content: &str, created_at: i64) -> uuid::Uuid {
        let mut note = Note::new("local", "message", content);
        note.created_at = created_at;
        note.properties = Some(json!({
            "direction": "outbound",
            "to_actor": "email:recipient@example.com",
            "subject": "subject",
            "thread_id": "thread",
            "external_id": format!("<{}@example.com>", note.id),
            "delivery_attempts": 2,
            "next_attempt_at": "2000-01-01T00:00:00Z",
            "last_error": "earlier known refusal",
            "unrelated": true
        }));
        let id = note.id;
        self.runtime
            .backend()
            .notes_for_namespace("local")
            .unwrap()
            .upsert_note(note)
            .await
            .unwrap();
        id
    }

    async fn note(&self, id: uuid::Uuid) -> Note {
        self.runtime
            .notes(&self.token)
            .unwrap()
            .get_note(id)
            .await
            .unwrap()
            .unwrap()
    }

    async fn cycle(&self, channel: &dyn Channel) {
        channel_outbox_once(
            channel,
            &self.runtime,
            &Namespace::local(),
            "sender@example.com",
            "example.com",
            &["recipient@example.com".into()],
            &tokio_util::sync::CancellationToken::new(),
        )
        .await
        .unwrap();
    }
}

struct DeliveryChannel {
    sent: Mutex<Vec<ChannelEnvelope>>,
}

#[async_trait]
impl Channel for DeliveryChannel {
    fn kind(&self) -> &'static str {
        "email"
    }

    fn slug(&self) -> String {
        "sender@example.com".into()
    }

    async fn send(&self, envelope: ChannelEnvelope) -> Result<(), ChannelError> {
        let uncertain = envelope.content == "uncertain body";
        self.sent.lock().unwrap().push(envelope);
        if uncertain {
            Err(ChannelError::DeliveryUnknown(
                "raw SMTP diagnostic must not become the hold reason".into(),
            ))
        } else {
            Ok(())
        }
    }

    async fn poll(&self, _: DateTime<Utc>) -> Result<Vec<ChannelEnvelope>, ChannelError> {
        Ok(Vec::new())
    }
}

#[tokio::test]
async fn unknown_outbox_result_holds_the_note_and_continues_other_delivery() {
    let fixture = Fixture::new();
    let healthy = fixture.seed("healthy body", 1_000_000).await;
    let uncertain = fixture.seed("uncertain body", 2_000_000).await;
    let before = fixture.note(uncertain).await;
    let channel = DeliveryChannel {
        sent: Mutex::new(Vec::new()),
    };
    fixture.cycle(&channel).await;
    let held = fixture.note(uncertain).await;
    let mut expected = before.properties.clone().unwrap();
    expected.as_object_mut().unwrap().remove("next_attempt_at");
    expected["delivery_hold"] = json!("delivery_unknown");
    expected["delivery_hold_reason"] =
        json!("SMTP body attempt did not establish a final delivery outcome");
    let held_at = held.properties.as_ref().unwrap()["delivery_hold_at"]
        .as_str()
        .unwrap();
    DateTime::parse_from_rfc3339(held_at).unwrap();
    expected["delivery_hold_at"] = json!(held_at);
    assert_eq!(held.properties.as_ref(), Some(&expected));
    assert_eq!(held.content, before.content);
    assert_eq!(held.created_at, before.created_at);
    assert_eq!(held.namespace, before.namespace);
    assert_eq!(held.kind, before.kind);
    assert_eq!(
        fixture.note(healthy).await.properties.unwrap()["delivery"],
        "delivered"
    );
    {
        let sent = channel.sent.lock().unwrap();
        assert_eq!(sent.len(), 2, "uncertainty must not block the next row");
        assert_eq!(sent[0].content, "uncertain body");
        assert_eq!(sent[1].content, "healthy body");
        assert_eq!(
            sent[0].message_id,
            Some(format!("<{uncertain}@example.com>"))
        );
    }
    assert_eq!(
        fixture
            .runtime
            .sender_transport_status(&fixture.token, uncertain)
            .await
            .unwrap(),
        TransportStatus::Unknown,
        "an SMTP hold is not an ADR-105 sender transport record or receipt"
    );
    fixture.cycle(&channel).await;
    assert_eq!(channel.sent.lock().unwrap().len(), 2, "no automatic resend");
    assert_eq!(fixture.note(uncertain).await, held);

    // Exercise the normal public update handler, not a fixture-only metadata mutator.
    for key in ["delivery_hold", "delivery_hold_reason", "delivery_hold_at"] {
        let reply = fixture
            .server
            .dispatch_request_local(crate::tools::request::RequestParams {
                ops: format!(
                    "update(id={}, properties={})",
                    json!(uncertain),
                    json!({key: null})
                ),
                format: Some("json".into()),
                presentation: Some("verbose".into()),
                ..Default::default()
            })
            .await
            .unwrap();
        let reply: Value = serde_json::from_str(&reply).unwrap();
        assert_eq!(reply["results"][0]["ok"], false, "{reply}");
        assert!(
            reply["results"][0]["error"].to_string().contains(key),
            "{reply}"
        );
        assert_eq!(fixture.note(uncertain).await, held);
    }
    fixture.cycle(&channel).await;
    assert_eq!(channel.sent.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn unknown_holds_are_excluded_before_the_outbox_page_bound() {
    let fixture = Fixture::new();
    let healthy = fixture.seed("healthy body", 1_000_000).await;
    // The real outbox scans at most 200 rows. Every held row sorts ahead of healthy.
    for index in 0..200 {
        let id = fixture.seed("already held", 2_000_000 + index).await;
        fixture
            .runtime
            .hold_outbound_message_delivery_unknown(&fixture.token, id)
            .await
            .unwrap();
    }
    let channel = DeliveryChannel {
        sent: Mutex::new(Vec::new()),
    };
    fixture.cycle(&channel).await;
    assert_eq!(
        fixture.note(healthy).await.properties.unwrap()["delivery"],
        "delivered"
    );
    let sent = channel.sent.lock().unwrap();
    assert_eq!(
        sent.len(),
        1,
        "filtering holds after the page cap starves this row"
    );
    assert_eq!(sent[0].content, "healthy body");
}

#[tokio::test]
async fn an_unknown_result_whose_hold_is_refused_is_not_sent_again_and_is_counted() {
    let fixture = Fixture::new();
    let uncertain = fixture.seed("uncertain body", 2_000_000).await;
    // Refuse the delivery-unknown hold write itself, so the unknown result cannot be recorded.
    for event in ["UPDATE", "INSERT"] {
        fixture
            .runtime
            .sql()
            .writer()
            .await
            .unwrap()
            .execute(khive_storage::types::SqlStatement {
                sql: format!(
                    "CREATE TRIGGER refuse_unknown_hold_{event} BEFORE {event} ON notes \
                     WHEN json_extract(NEW.properties, '$.delivery_hold') = 'delivery_unknown' \
                     BEGIN SELECT RAISE(ABORT, 'hold refused'); END"
                ),
                params: vec![],
                label: Some("refuse_unknown_hold_fixture".into()),
            })
            .await
            .unwrap();
    }
    let channel = DeliveryChannel {
        sent: Mutex::new(Vec::new()),
    };
    let domains =
        khive_runtime::EmailMessageIdDomains::from_mailbox_and_history("sender@example.com", "")
            .unwrap();
    let runtime = fixture.runtime.clone().with_outbound_email_policy(
        khive_runtime::OutboundEmailPolicy::configured(vec!["recipient@example.com".into()])
            .unwrap(),
    );
    let cancellation = tokio_util::sync::CancellationToken::new();
    let mut pause_until = None;
    let mut unrecorded = outbox::UnrecordedUnknownHolds::default();
    let mut pass = async |unrecorded: &mut outbox::UnrecordedUnknownHolds| {
        outbox::outbox_pass(
            outbox::OutboxChannels::Single(&channel),
            outbox::OutboxPolicy::Email {
                mailbox: "sender@example.com",
                domains: &domains,
            },
            &runtime,
            &Namespace::local(),
            &cancellation,
            &mut pause_until,
            unrecorded,
        )
        .await
        .unwrap();
    };
    pass(&mut unrecorded).await;
    pass(&mut unrecorded).await;
    assert_eq!(
        channel.sent.lock().unwrap().len(),
        1,
        "the second pass must not send the unrecorded message again"
    );
    assert!(unrecorded.contains(&uncertain));
    let props = fixture.note(uncertain).await.properties.unwrap();
    assert!(
        props.get("delivery_hold").is_none_or(Value::is_null),
        "the hold write was refused, so the row still reads pending: {props}"
    );

    let health = async || {
        let reply = fixture
            .server
            .dispatch_request_local(crate::tools::request::RequestParams {
                ops: "comm.health()".into(),
                format: Some("json".into()),
                presentation: Some("verbose".into()),
                ..Default::default()
            })
            .await
            .unwrap();
        let mut reply: Value = serde_json::from_str(&reply).unwrap();
        reply["results"][0]["result"]["channels"][0]["outbox"].take()
    };
    let outbox = health().await;
    assert_eq!(outbox["unrecorded_delivery_unknown_results"], 1, "{outbox}");
    assert_eq!(outbox["held_delivery_unknown_rows"], 0, "{outbox}");
    assert_eq!(outbox["pending_rows_seen"], 1, "{outbox}");

    for event in ["UPDATE", "INSERT"] {
        runtime
            .sql()
            .writer()
            .await
            .unwrap()
            .execute(khive_storage::types::SqlStatement {
                sql: format!("DROP TRIGGER refuse_unknown_hold_{event}"),
                params: vec![],
                label: Some("restore_unknown_hold_fixture".into()),
            })
            .await
            .unwrap();
    }
    pass(&mut unrecorded).await;
    assert!(unrecorded.is_empty());
    assert_eq!(channel.sent.lock().unwrap().len(), 1);
    let held = fixture.note(uncertain).await.properties.unwrap();
    assert_eq!(held["delivery_hold"], "delivery_unknown");
    assert_eq!(held["delivery_attempts"], 2);
    assert_eq!(held["external_id"], props["external_id"]);
    assert!(held.get("next_attempt_at").is_none());
    let outbox = health().await;
    assert_eq!(outbox["unrecorded_delivery_unknown_results"], 0, "{outbox}");
    assert_eq!(outbox["held_delivery_unknown_rows"], 1, "{outbox}");
    assert_eq!(outbox["pending_rows_seen"], 0, "{outbox}");
}

#[test]
fn delivery_unknown_uses_the_existing_transport_heartbeat_class() {
    assert_eq!(
        channel_error_class(&ChannelError::DeliveryUnknown("absent final reply".into())),
        "transport"
    );
    assert_eq!(
        channel_error_class(&ChannelError::Transport("early interruption".into())),
        "transport"
    );
    assert_eq!(
        channel_error_class(&ChannelError::PermanentTransport("550 refusal".into())),
        "transport"
    );
    assert_eq!(
        channel_error_class(&ChannelError::Auth("auth refusal".into())),
        "auth"
    );
}
