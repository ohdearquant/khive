// Included in smtp::tests to reuse the real scripted connection and cache fixture.

fn identified_message() -> Message {
    build_message(
        "sender@example.com",
        "recipient@example.com",
        "subject",
        ".first\r\nbody",
        None,
        Some("<same-attempt@example.com>"),
        None,
        None,
        None,
    )
    .unwrap()
}

async fn deliver_message(
    connector: &LettreSmtp,
    server: &ScriptedSmtp,
    message: Message,
) -> Result<(), ChannelError> {
    tokio::time::timeout(
        Duration::from_secs(2),
        connector.send_message_with_connect(
            message,
            Credentials::new("sender@example.com".into(), "test-password".into()),
            &[Mechanism::Plain],
            |_| server.connect(),
        ),
    )
    .await
    .expect("scripted delivery must finish")
}

#[tokio::test]
async fn smtp_unknown_after_complete_body_is_not_retried_or_cached() {
    let mut script = successful_session(Mechanism::Plain, "test-password", 1);
    script.last_mut().unwrap().1.clear();
    script.push(("CLOSE".into(), String::new()));
    let server = ScriptedSmtp::new(vec![script]);
    let connector = LettreSmtp::new("unused.invalid", 587, "unused", "unused");
    let outcome = deliver_message(&connector, &server, identified_message()).await;
    let cached = connector.connection.lock().await.is_some();
    drop(connector);
    let counts = server.finish().await;
    // The peer proves the entire body and dot arrived before this exact oracle.
    assert_eq!((counts.connections, counts.messages), (1, 1));
    assert!(counts.bodies[0].contains("Message-ID: <same-attempt@example.com>\r\n"));
    assert!(!cached);
    assert!(matches!(outcome, Err(ChannelError::DeliveryUnknown(_))));
}

#[tokio::test]
async fn smtp_unknown_rcpt_close_remains_transient_and_explicit_retry_keeps_id() {
    let mut early = successful_session(Mechanism::Plain, "test-password", 1);
    early.truncate(5); // EHLO, AUTH, NOOP, MAIL, RCPT; no DATA or body.
    early.last_mut().unwrap().1.clear();
    early.push(("CLOSE".into(), String::new()));
    let server = ScriptedSmtp::new(vec![
        early,
        successful_session(Mechanism::Plain, "test-password", 1),
    ]);
    let connector = LettreSmtp::new("unused.invalid", 587, "unused", "unused");
    let message = identified_message();
    let original = message.formatted();
    let early = deliver_message(&connector, &server, message.clone()).await;
    let cached_after_failure = connector.connection.lock().await.is_some();
    let before_retry = {
        let counts = server.counts.lock().unwrap();
        (counts.connections, counts.messages)
    };
    let remaining_scripts = server.scripts.lock().unwrap().len();
    let later = deliver_message(&connector, &server, message.clone()).await;
    drop(connector);
    let counts = server.finish().await;
    assert!(matches!(early, Err(ChannelError::Transport(_))));
    assert!(!cached_after_failure);
    assert_eq!(before_retry, (1, 0));
    assert_eq!(
        remaining_scripts, 1,
        "no hidden retry consumed the next session"
    );
    assert!(later.is_ok(), "{later:?}");
    assert_eq!(message.formatted(), original);
    assert_eq!((counts.connections, counts.messages), (2, 1));
    assert!(counts.bodies[0].contains("Message-ID: <same-attempt@example.com>\r\n"));
}

#[tokio::test]
async fn smtp_unknown_requires_exact_354_before_sending_any_body() {
    for response in ["250 unexpected completion", "350 unexpected intermediate"] {
        let mut script = successful_session(Mechanism::Plain, "test-password", 1);
        script.truncate(6);
        script.last_mut().unwrap().1 = format!("{response}\r\n");
        let server = ScriptedSmtp::new(vec![script]);
        let connector = LettreSmtp::new("unused.invalid", 587, "unused", "unused");
        let result =
            scripted_delivery(&connector, &server, Mechanism::Plain, "test-password").await;
        let cached = connector.connection.lock().await.is_some();
        drop(connector);
        // The script ends at DATA and rejects any extra byte, including QUIT.
        let counts = server.finish().await;
        assert_eq!((counts.connections, counts.messages), (1, 0), "{response}");
        assert!(!cached, "{response}");
        assert!(
            matches!(result, Err(ChannelError::Transport(_))),
            "{response}: {result:?}"
        );
    }
}

#[tokio::test]
async fn smtp_unknown_final_reply_matrix_distinguishes_known_refusals() {
    for (response, expected) in [
        ("250 queued", "success"),
        ("450 temporarily refused", "transient"),
        ("550 permanently refused", "permanent"),
        ("354 still intermediate", "unknown"),
        ("350 still intermediate", "unknown"),
        ("not an SMTP reply", "unknown"),
    ] {
        let mut script = successful_session(Mechanism::Plain, "test-password", 1);
        script.last_mut().unwrap().1 = format!("{response}\r\n");
        let server = ScriptedSmtp::new(vec![script]);
        let connector = LettreSmtp::new("unused.invalid", 587, "unused", "unused");
        let result =
            scripted_delivery(&connector, &server, Mechanism::Plain, "test-password").await;
        let cached = connector.connection.lock().await.is_some();
        drop(connector);
        // A post-body cleanup command would fail this peer; definite outcomes
        // must return without an additional network wait.
        let counts = server.finish().await;
        assert_eq!((counts.connections, counts.messages), (1, 1), "{response}");
        assert_eq!(cached, expected == "success", "{response}");
        let actual = match result {
            Ok(()) => "success",
            Err(ChannelError::Transport(_)) => "transient",
            Err(ChannelError::PermanentTransport(_)) => "permanent",
            Err(ChannelError::DeliveryUnknown(_)) => "unknown",
            Err(error) => panic!("unexpected final outcome: {error:?}"),
        };
        assert_eq!(actual, expected, "{response}");
    }
}

#[tokio::test(start_paused = true)]
async fn smtp_unknown_cleanup_deadline_preserves_known_pre_body_refusal() {
    for (reply, permanent) in [("450 try later", false), ("550 refused", true)] {
        let mut script = successful_session(Mechanism::Plain, "test-password", 1);
        script.truncate(5);
        script.last_mut().unwrap().1 = format!("{reply}\r\n");
        script.push(("QUIT".into(), String::new()));
        let server = ScriptedSmtp::new(vec![script]);
        let connector = LettreSmtp::new("unused.invalid", 587, "unused", "unused");
        let result = connector
            .send_message_with_connect_timeout(
                test_message(),
                Credentials::new("sender@example.com".into(), "test-password".into()),
                &[Mechanism::Plain],
                |_| server.connect(),
                Duration::from_millis(200),
            )
            .await;
        let cached = connector.connection.lock().await.is_some();
        drop(connector);
        let counts = server.finish().await;
        assert_eq!(counts.messages, 0);
        assert!(!cached);
        assert!(counts.commands.iter().any(|command| command == "QUIT\r\n"));
        assert!(
            if permanent {
                matches!(result, Err(ChannelError::PermanentTransport(_)))
            } else {
                matches!(result, Err(ChannelError::Transport(_)))
            },
            "{reply}: {result:?}"
        );
    }
}

fn capability_message(utf8_envelope: bool, eight_bit: bool) -> Message {
    use lettre::{address::Envelope, message::header::ContentTransferEncoding};
    let envelope = Envelope::new(
        Some(
            if utf8_envelope {
                "séndér@example.com"
            } else {
                "sender@example.com"
            }
            .parse()
            .unwrap(),
        ),
        vec!["recipient@example.com".parse().unwrap()],
    )
    .unwrap();
    Message::builder()
        .from("sender@example.com".parse().unwrap())
        .to("recipient@example.com".parse().unwrap())
        .envelope(envelope)
        .message_id(Some("<capability@example.com>".into()))
        .header(if eight_bit {
            ContentTransferEncoding::EightBit
        } else {
            ContentTransferEncoding::SevenBit
        })
        .body(
            if eight_bit {
                ".héllo\r\nbody"
            } else {
                ".hello\r\nbody"
            }
            .to_string(),
        )
        .unwrap()
}

#[tokio::test]
async fn smtp_unknown_preserves_capability_checks_options_and_body_encoding() {
    for (utf8_envelope, eight_bit) in [(true, false), (false, true), (true, true)] {
        for supported in [false, true] {
            let message = capability_message(utf8_envelope, eight_bit);
            assert_eq!(!message.formatted().is_ascii(), eight_bit);
            let mut script = successful_session(Mechanism::Plain, "test-password", 1);
            if supported {
                script[0].1 =
                    "250-scripted\r\n250-SMTPUTF8\r\n250-8BITMIME\r\n250 AUTH PLAIN XOAUTH2\r\n"
                        .into();
            } else {
                script.truncate(3); // Unsupported capability must refuse before MAIL.
            }
            let server = ScriptedSmtp::new(vec![script]);
            let connector = LettreSmtp::new("unused.invalid", 587, "unused", "unused");
            let result = deliver_message(&connector, &server, message).await;
            drop(connector);
            let counts = server.finish().await;
            assert_eq!(counts.messages, usize::from(supported));
            if supported {
                assert!(result.is_ok(), "{result:?}");
                let mail = counts
                    .commands
                    .iter()
                    .find(|command| command.starts_with("MAIL FROM:"))
                    .unwrap();
                assert_eq!(mail.contains(" SMTPUTF8"), utf8_envelope, "{mail}");
                assert_eq!(mail.contains(" BODY=8BITMIME"), eight_bit, "{mail}");
                assert!(mail.contains(if utf8_envelope {
                    "<séndér@example.com>"
                } else {
                    "<sender@example.com>"
                }));
                let body = &counts.bodies[0];
                assert!(
                    body.contains(if eight_bit {
                        "\r\n..héllo\r\nbody\r\n"
                    } else {
                        "\r\n..hello\r\nbody\r\n"
                    }),
                    "{body}"
                );
                assert!(body.contains("Message-ID: <capability@example.com>\r\n"));
            } else {
                assert!(
                    matches!(result, Err(ChannelError::Transport(_))),
                    "{result:?}"
                );
                assert!(!counts
                    .commands
                    .iter()
                    .any(|command| command.starts_with("MAIL FROM:")));
            }
        }
    }
}

#[tokio::test]
async fn smtp_unknown_does_not_enable_partial_recipient_delivery() {
    let mut script = successful_session(Mechanism::Plain, "test-password", 1);
    script.truncate(5); // First recipient is accepted.
    script.extend([
        step("RCPT TO:<second@example.com>", "550 refused"),
        step("QUIT", "221 bye"),
    ]);
    let server = ScriptedSmtp::new(vec![script]);
    let connector = LettreSmtp::new("unused.invalid", 587, "unused", "unused");
    let message = Message::builder()
        .from("sender@example.com".parse().unwrap())
        .to("recipient@example.com".parse().unwrap())
        .to("second@example.com".parse().unwrap())
        .body("body".to_string())
        .unwrap();
    let result = deliver_message(&connector, &server, message).await;
    let cached = connector.connection.lock().await.is_some();
    drop(connector);
    let counts = server.finish().await;
    assert_eq!((counts.connections, counts.messages), (1, 0));
    assert_eq!(
        counts
            .commands
            .iter()
            .filter(|command| command.starts_with("RCPT TO:"))
            .count(),
        2
    );
    assert!(!cached);
    assert!(matches!(result, Err(ChannelError::PermanentTransport(_))));
}
