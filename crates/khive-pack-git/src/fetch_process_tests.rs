use super::*;

#[tokio::test]
async fn fetch_process_spawn_timeout_and_oversized_stderr_are_actual_outcomes() {
    let dir = tempfile::tempdir().unwrap();
    let result = run_group(
        isolated(dir.path().join("absent-program")),
        Duration::from_secs(1),
    )
    .await;
    assert_eq!(
        result,
        Err(fetch_diagnostics::failure(FetchTransportClass::Spawn))
    );

    let mut overflow = isolated("/bin/sh");
    overflow.args(["-c", "while :; do printf '0123456789012345678901234567890123456789012345678901234567890123456789' >&2; done"]);
    assert_eq!(
        run_group(overflow, Duration::from_secs(5)).await,
        Err(fetch_diagnostics::failure(
            FetchTransportClass::Unclassified
        ))
    );

    let marker = dir.path().join("descendant-survived");
    let mut timeout = isolated("/bin/sh");
    timeout.args([
        "-c",
        "(sleep 1; printf survived > \"$1\") & wait",
        "fixture",
    ]);
    timeout.arg(&marker);
    assert_eq!(
        run_group(timeout, Duration::from_millis(50)).await,
        Err(fetch_diagnostics::failure(FetchTransportClass::Timeout))
    );
    tokio::time::sleep(Duration::from_millis(1100)).await;
    assert!(
        !marker.exists(),
        "a descendant escaped process-group termination"
    );
}

#[tokio::test]
async fn fetch_stderr_read_error_is_io() {
    struct FailingPipe;

    impl AsyncRead for FailingPipe {
        fn poll_read(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
            _buf: &mut tokio::io::ReadBuf<'_>,
        ) -> std::task::Poll<std::io::Result<()>> {
            std::task::Poll::Ready(Err(std::io::Error::other("fixture read failure")))
        }
    }

    assert_eq!(
        bounded_fetch_stderr(FailingPipe).await,
        Err(FetchTransportClass::Io)
    );
}

#[tokio::test]
async fn fetch_process_nonzero_exit_keeps_bounded_evidence_for_classification() {
    for (text, class) in [
        (
            "Could not resolve host: fixture.invalid",
            FetchTransportClass::Dns,
        ),
        (
            "Failed to connect to fixture.invalid",
            FetchTransportClass::Connect,
        ),
        ("SSL certificate problem: fixture", FetchTransportClass::Tls),
        (
            "The requested URL returned error: 503",
            FetchTransportClass::Http,
        ),
        ("Authentication failed", FetchTransportClass::Auth),
        ("a new diagnostic", FetchTransportClass::Unclassified),
    ] {
        let mut child = isolated("/bin/sh");
        child.args(["-c", "printf '%s' \"$1\" >&2; exit 128", "fixture", text]);
        let (success, evidence) = run_group(child, Duration::from_secs(5)).await.unwrap();
        assert!(!success);
        assert_eq!(fetch_diagnostics::classify(&evidence).class(), class);
    }
}
