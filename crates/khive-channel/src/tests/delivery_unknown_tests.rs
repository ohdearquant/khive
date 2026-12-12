#[test]
fn delivery_unknown_is_distinct_from_known_transport_failure() {
    // Classification follows the typed outcome, never words resembling a reply code.
    for detail in [
        "connection reset",
        "550 rejected",
        "421 busy",
        "",
        "réponse absente",
    ] {
        let error = ChannelError::DeliveryUnknown(detail.into());
        assert_eq!(
            error.delivery_failure_class(),
            DeliveryFailureClass::Unknown
        );
        assert_eq!(
            error.to_string(),
            format!("delivery outcome unknown: {detail}")
        );
        assert_eq!(
            ChannelError::Transport(detail.into()).delivery_failure_class(),
            DeliveryFailureClass::Transient
        );
        assert_eq!(
            ChannelError::PermanentTransport(detail.into()).delivery_failure_class(),
            DeliveryFailureClass::Permanent
        );
    }
    assert_eq!(
        ChannelError::RateLimited {
            message: "retry after a known refusal".into(),
            retry_after: std::time::Duration::from_secs(30),
        }
        .delivery_failure_class(),
        DeliveryFailureClass::Transient
    );
}

#[tokio::test]
async fn legacy_receipt_adapter_preserves_delivery_unknown_without_retrying() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct UncertainChannel(AtomicUsize);

    #[async_trait]
    impl Channel for UncertainChannel {
        fn kind(&self) -> &'static str {
            "uncertain"
        }

        async fn send(&self, _: ChannelEnvelope) -> Result<(), ChannelError> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Err(ChannelError::DeliveryUnknown("final reply absent".into()))
        }

        async fn poll(&self, _: DateTime<Utc>) -> Result<Vec<ChannelEnvelope>, ChannelError> {
            Ok(Vec::new())
        }
    }

    let channel = UncertainChannel(AtomicUsize::new(0));
    let error = channel
        .send_with_receipt(ChannelEnvelope::new(
            "email:a@example.com",
            "email:b@example.com",
            "hello",
        ))
        .await
        .expect_err("uncertainty must not become legacy acceptance");
    assert!(
        matches!(&error, ChannelError::DeliveryUnknown(detail) if detail == "final reply absent"),
        "{error:?}"
    );
    assert_eq!(
        error.delivery_failure_class(),
        DeliveryFailureClass::Unknown
    );
    assert_eq!(channel.0.load(Ordering::SeqCst), 1, "no internal resend");
}
