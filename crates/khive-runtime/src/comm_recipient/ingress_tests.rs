use super::*;
use khive_channel::DeliveryReceiptBinding;

fn enrollment() -> RecipientEnrollment {
    RecipientEnrollment {
        realm: "example".into(),
        agent_id: Uuid::new_v4().to_string(),
        device_id: Uuid::new_v4(),
        key_epoch: 1,
    }
}

fn binding_for(enrollment: &RecipientEnrollment) -> DeliveryReceiptBinding {
    DeliveryReceiptBinding {
        protocol_version: 1,
        logical_message_id: Uuid::new_v4(),
        sender_agent_id: Uuid::new_v4().to_string(),
        recipient_agent_id: enrollment.agent_id.clone(),
        recipient_device_id: enrollment.device_id,
        recipient_key_epoch: enrollment.key_epoch,
        contact_generation: 1,
        delivery_attempt_id: Uuid::new_v4(),
    }
}

fn ticket_for(enrollment: &RecipientEnrollment) -> InboundReceiptTicket {
    InboundReceiptTicket::new(binding_for(enrollment), 1)
}

fn hello() -> VerifiedInboundContent {
    VerifiedInboundContent::message("hello", None, None, None, None, "2026-09-01T12:34:56Z")
}

fn table_count(runtime: &KhiveRuntime, table: &str) -> i64 {
    runtime
        .backend()
        .pool()
        .writer()
        .unwrap()
        .autocommit(|conn| {
            Ok(conn.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))?)
        })
        .unwrap()
}

fn assert_nothing_committed(runtime: &KhiveRuntime, case: &str) {
    for table in [
        "notes",
        "comm_recipient_quarantine",
        "comm_recipient_replay",
        "comm_ack_work",
    ] {
        assert_eq!(table_count(runtime, table), 0, "{case}: {table}");
    }
}

async fn register(
    runtime: &KhiveRuntime,
    authority: &IngressAuthority,
    slug: &str,
    enrollment: RecipientEnrollment,
    actor: &str,
) -> RecipientIngress {
    runtime
        .register_recipient_ingress(authority, "khive", slug, enrollment, actor, "local")
        .await
        .unwrap()
}

#[tokio::test]
async fn ingress_authority_is_claimed_once_per_instance() {
    let runtime = KhiveRuntime::memory().unwrap();
    let _authority = runtime.claim_ingress_authority().unwrap();
    assert!(runtime.claim_ingress_authority().is_err());
    assert!(
        runtime.clone().claim_ingress_authority().is_err(),
        "a clone is the same instance"
    );
    let other = KhiveRuntime::memory().unwrap();
    assert!(other.claim_ingress_authority().is_ok());
}

#[tokio::test]
async fn a_view_bound_to_its_core_backend_has_no_claimable_authority() {
    let runtime = KhiveRuntime::memory().unwrap();
    let core = runtime.core();
    if core.recipient_ingress.instance == runtime.recipient_ingress.instance {
        // A primary runtime is its own core: one instance, one claim.
        let _authority = core.claim_ingress_authority().unwrap();
        assert!(runtime.claim_ingress_authority().is_err());
    } else {
        assert!(core.claim_ingress_authority().is_err());
    }
}

#[tokio::test]
async fn an_authority_of_another_instance_registers_nothing() {
    let first = KhiveRuntime::memory().unwrap();
    let second = KhiveRuntime::memory().unwrap();
    let first_authority = first.claim_ingress_authority().unwrap();
    let second_authority = second.claim_ingress_authority().unwrap();
    assert!(second
        .register_recipient_ingress(
            &first_authority,
            "khive",
            "device",
            enrollment(),
            "lambda:receiver",
            "local",
        )
        .await
        .is_err());
    assert!(second
        .unregister_recipient_ingress(&first_authority, "khive", "device")
        .await
        .is_err());
    assert!(!second
        .unregister_recipient_ingress(&second_authority, "khive", "device")
        .await
        .unwrap());
}

#[tokio::test]
async fn a_handle_of_another_instance_commits_nothing() {
    let enrolled = enrollment();
    let first = KhiveRuntime::memory().unwrap();
    let second = KhiveRuntime::memory().unwrap();
    let first_authority = first.claim_ingress_authority().unwrap();
    let second_authority = second.claim_ingress_authority().unwrap();
    let first_handle = register(
        &first,
        &first_authority,
        "device",
        enrolled.clone(),
        "lambda:receiver",
    )
    .await;
    let _second_handle = register(
        &second,
        &second_authority,
        "device",
        enrolled.clone(),
        "lambda:receiver",
    )
    .await;
    let refused = second
        .ingest_verified_recipient(&first_handle, ticket_for(&enrolled), hello(), vec![])
        .await
        .unwrap_err();
    assert!(
        matches!(
            refused,
            RuntimeError::StaleRecipientIngress(StaleIngressHandle::AnotherInstance)
        ),
        "{refused:?}"
    );
    assert_eq!(
        refused.to_string(),
        "invalid input: recipient ingress handle belongs to another runtime instance"
    );
    assert_nothing_committed(&second, "another instance");
}

#[test]
fn a_stale_handle_projects_as_the_invalid_input_it_replaced() {
    for reason in [
        StaleIngressHandle::AnotherInstance,
        StaleIngressHandle::NoLongerRegistered,
    ] {
        let typed = RuntimeError::StaleRecipientIngress(reason);
        let untyped = RuntimeError::InvalidInput(reason.to_string());
        assert_eq!(typed.to_string(), untyped.to_string());
        assert_eq!(
            crate::runtime_error_value(typed, crate::DomainDisposition::NotCommitted),
            crate::runtime_error_value(untyped, crate::DomainDisposition::NotCommitted),
        );
    }
}

#[tokio::test]
async fn a_handle_refuses_on_a_second_instance_over_the_same_store() {
    let backend = std::sync::Arc::new(khive_db::StorageBackend::memory().unwrap());
    backend.pool().run_migrations().unwrap();
    let first = KhiveRuntime::from_backend(
        std::sync::Arc::clone(&backend),
        crate::RuntimeConfig::no_embeddings(),
    );
    let second = KhiveRuntime::from_backend(
        std::sync::Arc::clone(&backend),
        crate::RuntimeConfig::no_embeddings(),
    );
    let enrolled = enrollment();
    let first_authority = first.claim_ingress_authority().unwrap();
    let second_authority = second.claim_ingress_authority().unwrap();
    let first_handle = register(
        &first,
        &first_authority,
        "device",
        enrolled.clone(),
        "lambda:receiver",
    )
    .await;
    let _second_handle = register(
        &second,
        &second_authority,
        "device",
        enrolled.clone(),
        "lambda:receiver",
    )
    .await;
    assert!(second
        .ingest_verified_recipient(&first_handle, ticket_for(&enrolled), hello(), vec![])
        .await
        .is_err());
    assert_nothing_committed(&second, "second instance over the same store");
    assert!(
        first
            .ingest_verified_recipient(&first_handle, ticket_for(&enrolled), hello(), vec![])
            .await
            .unwrap()
            .created
    );
}

#[tokio::test]
async fn a_handle_for_one_slug_refuses_a_delivery_for_another() {
    let runtime = KhiveRuntime::memory().unwrap();
    let authority = runtime.claim_ingress_authority().unwrap();
    let (a, b) = (enrollment(), enrollment());
    let handle_a = register(&runtime, &authority, "device-a", a.clone(), "lambda:a").await;
    let _handle_b = register(&runtime, &authority, "device-b", b.clone(), "lambda:b").await;
    let refused = runtime
        .ingest_verified_recipient(&handle_a, ticket_for(&b), hello(), vec![])
        .await
        .unwrap_err();
    assert!(
        matches!(refused, RuntimeError::InvalidInput(_)),
        "a ticket for another recipient refuses the delivery, not the handle: {refused:?}"
    );
    assert_nothing_committed(&runtime, "recipient of another slug");

    let own = runtime
        .ingest_verified_recipient(&handle_a, ticket_for(&a), hello(), vec![])
        .await
        .unwrap();
    let props = own.note.unwrap().properties.unwrap();
    assert_eq!(props["to_actor"], "lambda:a");
    assert_eq!(props["channel_slug"], "device-a");
}

#[tokio::test]
async fn namespace_actor_and_channel_come_from_the_handle() {
    let runtime = KhiveRuntime::memory().unwrap();
    let authority = runtime.claim_ingress_authority().unwrap();
    let enrolled = enrollment();
    let handle = runtime
        .register_recipient_ingress(
            &authority,
            "relay",
            "inbox",
            enrolled.clone(),
            "lambda:receiver",
            "inbound-ns",
        )
        .await
        .unwrap();
    assert_eq!(handle.kind(), "relay");
    assert_eq!(handle.slug(), "inbox");
    assert_eq!(handle.actor(), "lambda:receiver");
    assert_eq!(handle.namespace(), "inbound-ns");
    assert_eq!(handle.enrollment(), &enrolled);

    let result = runtime
        .ingest_verified_recipient(&handle, ticket_for(&enrolled), hello(), vec![])
        .await
        .unwrap();
    let note = result.note.unwrap();
    assert_eq!(note.namespace, "inbound-ns");
    let props = note.properties.unwrap();
    assert_eq!(props["to_actor"], "lambda:receiver");
    assert_eq!(props["channel_kind"], "relay");
    assert_eq!(props["channel_slug"], "inbox");
    assert!(runtime
        .list_notes(&NamespaceToken::local(), Some("message"), 10, 0)
        .await
        .unwrap()
        .is_empty());
}

#[tokio::test]
async fn a_handle_refuses_once_its_registration_changes() {
    for change in [
        "unregistered",
        "registered again",
        "actor changed",
        "recipient changed",
        "key epoch changed",
        "namespace changed",
    ] {
        let runtime = KhiveRuntime::memory().unwrap();
        let authority = runtime.claim_ingress_authority().unwrap();
        let enrolled = enrollment();
        let handle = register(
            &runtime,
            &authority,
            "device",
            enrolled.clone(),
            "lambda:receiver",
        )
        .await;
        let replacement = match change {
            "unregistered" => {
                assert!(runtime
                    .unregister_recipient_ingress(&authority, "khive", "device")
                    .await
                    .unwrap());
                None
            }
            "registered again" => Some(
                register(
                    &runtime,
                    &authority,
                    "device",
                    enrolled.clone(),
                    "lambda:receiver",
                )
                .await,
            ),
            "actor changed" => Some(
                register(
                    &runtime,
                    &authority,
                    "device",
                    enrolled.clone(),
                    "lambda:other",
                )
                .await,
            ),
            "recipient changed" => Some(
                register(
                    &runtime,
                    &authority,
                    "device",
                    enrollment(),
                    "lambda:receiver",
                )
                .await,
            ),
            "namespace changed" => Some(
                runtime
                    .register_recipient_ingress(
                        &authority,
                        "khive",
                        "device",
                        enrolled.clone(),
                        "lambda:receiver",
                        "elsewhere",
                    )
                    .await
                    .unwrap(),
            ),
            "key epoch changed" => Some(
                register(
                    &runtime,
                    &authority,
                    "device",
                    RecipientEnrollment {
                        key_epoch: 2,
                        ..enrolled.clone()
                    },
                    "lambda:receiver",
                )
                .await,
            ),
            _ => unreachable!("fixed cases"),
        };
        let refused = runtime
            .ingest_verified_recipient(&handle, ticket_for(&enrolled), hello(), vec![])
            .await
            .unwrap_err();
        assert!(
            matches!(
                refused,
                RuntimeError::StaleRecipientIngress(StaleIngressHandle::NoLongerRegistered)
            ),
            "{change}: {refused:?}"
        );
        assert_eq!(
            refused.to_string(),
            "invalid input: recipient ingress handle is no longer registered",
            "{change}"
        );
        assert_nothing_committed(&runtime, change);

        if let Some(replacement) = replacement {
            let current = replacement.enrollment().clone();
            let result = runtime
                .ingest_verified_recipient(&replacement, ticket_for(&current), hello(), vec![])
                .await
                .unwrap();
            assert!(result.created, "{change}");
            assert_eq!(
                result.note.unwrap().properties.unwrap()["to_actor"],
                replacement.actor(),
                "{change}"
            );
        }
    }
}

#[tokio::test]
async fn an_unregistered_channel_has_no_registration_to_remove() {
    let runtime = KhiveRuntime::memory().unwrap();
    let authority = runtime.claim_ingress_authority().unwrap();
    assert!(!runtime
        .unregister_recipient_ingress(&authority, "khive", "device")
        .await
        .unwrap());
    let _handle = register(
        &runtime,
        &authority,
        "device",
        enrollment(),
        "lambda:receiver",
    )
    .await;
    assert!(runtime
        .unregister_recipient_ingress(&authority, "khive", "device")
        .await
        .unwrap());
    assert!(!runtime
        .unregister_recipient_ingress(&authority, "khive", "device")
        .await
        .unwrap());
}

#[tokio::test]
async fn registration_refuses_an_invalid_route() {
    let runtime = KhiveRuntime::memory().unwrap();
    let authority = runtime.claim_ingress_authority().unwrap();
    let valid = enrollment();
    let with = |change: fn(&mut RecipientEnrollment)| {
        let mut enrolled = valid.clone();
        change(&mut enrolled);
        enrolled
    };
    let cases = [
        (
            "empty kind",
            "",
            "device",
            valid.clone(),
            "lambda:receiver",
            "local",
        ),
        (
            "empty slug",
            "khive",
            "",
            valid.clone(),
            "lambda:receiver",
            "local",
        ),
        (
            "spaced slug",
            "khive",
            "dev ice",
            valid.clone(),
            "lambda:receiver",
            "local",
        ),
        (
            "blank actor",
            "khive",
            "device",
            valid.clone(),
            " ",
            "local",
        ),
        (
            "empty namespace",
            "khive",
            "device",
            valid.clone(),
            "lambda:receiver",
            "",
        ),
        (
            "namespace character",
            "khive",
            "device",
            valid.clone(),
            "lambda:receiver",
            "in box",
        ),
        (
            "realm",
            "khive",
            "device",
            with(|e| e.realm = "Example".into()),
            "lambda:receiver",
            "local",
        ),
        (
            "empty realm",
            "khive",
            "device",
            with(|e| e.realm = String::new()),
            "lambda:receiver",
            "local",
        ),
        (
            "agent",
            "khive",
            "device",
            with(|e| e.agent_id = "not-a-uuid".into()),
            "lambda:receiver",
            "local",
        ),
        (
            "agent case",
            "khive",
            "device",
            with(|e| e.agent_id = e.agent_id.to_uppercase()),
            "lambda:receiver",
            "local",
        ),
        (
            "zero epoch",
            "khive",
            "device",
            with(|e| e.key_epoch = 0),
            "lambda:receiver",
            "local",
        ),
        (
            "wide epoch",
            "khive",
            "device",
            with(|e| e.key_epoch = u64::from(u32::MAX) + 1),
            "lambda:receiver",
            "local",
        ),
    ];
    for (case, kind, slug, enrolled, actor, namespace) in cases {
        assert!(
            runtime
                .register_recipient_ingress(&authority, kind, slug, enrolled, actor, namespace)
                .await
                .is_err(),
            "{case}"
        );
    }
    // A refused registration leaves nothing registered.
    assert!(!runtime
        .unregister_recipient_ingress(&authority, "khive", "device")
        .await
        .unwrap());
    let handle = register(
        &runtime,
        &authority,
        "device",
        valid.clone(),
        "lambda:receiver",
    )
    .await;
    assert!(
        runtime
            .ingest_verified_recipient(&handle, ticket_for(&valid), hello(), vec![])
            .await
            .unwrap()
            .created
    );
}

#[tokio::test]
async fn a_secret_in_a_message_settles_once_as_quarantine() {
    // Construct a synthetic detector fixture at runtime; never use a live credential.
    let credential_shape = format!("{}{}", ["g", "h", "p", "_"].concat(), "A".repeat(36));
    assert!(matches!(
        crate::secret_gate::check(&credential_shape),
        Err(RuntimeError::SecretDetected(_))
    ));
    for placement in ["body", "subject"] {
        let runtime = KhiveRuntime::memory().unwrap();
        let authority = runtime.claim_ingress_authority().unwrap();
        let enrolled = enrollment();
        let handle = register(
            &runtime,
            &authority,
            "device",
            enrolled.clone(),
            "lambda:receiver",
        )
        .await;
        let (body, subject) = match placement {
            "body" => (credential_shape.clone(), None),
            _ => ("hello".to_owned(), Some(credential_shape.clone())),
        };
        let message = || {
            VerifiedInboundContent::message(
                body.clone(),
                subject.clone(),
                Some(DeclaredMessageKind::Ask),
                Some(Uuid::new_v4()),
                Some("correlation".into()),
                "2026-09-01T12:34:56Z",
            )
        };
        let item = b"{\"ciphertext\":\"opaque test payload\"}".to_vec();
        let binding = binding_for(&enrolled);
        let first = runtime
            .ingest_verified_recipient(
                &handle,
                InboundReceiptTicket::new(binding.clone(), 1),
                message(),
                item.clone(),
            )
            .await
            .unwrap();
        assert!(first.created, "{placement}");
        assert_eq!(first.disposition, RecipientDisposition::Quarantined);
        assert!(first.note_id.is_none() && first.note.is_none());
        assert_eq!(table_count(&runtime, "notes"), 0, "{placement}");
        for table in [
            "comm_recipient_quarantine",
            "comm_recipient_replay",
            "comm_ack_work",
        ] {
            assert_eq!(table_count(&runtime, table), 1, "{placement}: {table}");
        }
        let (reason, kept, plaintext): (String, Vec<u8>, Option<String>) = runtime
            .backend()
            .pool()
            .writer()
            .unwrap()
            .autocommit(|conn| {
                Ok(conn.query_row(
                    "SELECT reason,delivery_item,parsed_plaintext FROM comm_recipient_quarantine",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )?)
            })
            .unwrap();
        assert_eq!(reason, "invalid_message", "{placement}");
        assert_eq!(kept, item, "{placement}");
        assert_eq!(plaintext, None, "{placement}");

        // Redelivery is answered from the durable claim, with a receipt of its own.
        let mut retry = binding;
        retry.delivery_attempt_id = Uuid::new_v4();
        let replay = runtime
            .ingest_verified_recipient(
                &handle,
                InboundReceiptTicket::new(retry, 1),
                message(),
                item.clone(),
            )
            .await
            .unwrap();
        assert!(!replay.created, "{placement}");
        assert_eq!(replay.disposition, RecipientDisposition::Quarantined);
        assert_eq!(table_count(&runtime, "notes"), 0, "{placement}");
        assert_eq!(table_count(&runtime, "comm_recipient_quarantine"), 1);
        assert_eq!(table_count(&runtime, "comm_ack_work"), 2, "{placement}");
    }
}
