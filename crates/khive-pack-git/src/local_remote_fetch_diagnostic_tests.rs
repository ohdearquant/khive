#[tokio::test]
async fn native_fetch_records_closed_diagnostics_without_retry_ref_or_object_changes() {
    let dir = tempfile::tempdir().unwrap();
    let program = dir.path().join("diagnostic-git");
    let evidence = dir.path().join("evidence");
    let calls = dir.path().join("transfers");
    let quote = |value: &str| format!("'{}'", value.replace('\'', "'\\''"));
    let f = Fixture::with_program(file_url, "", || {
        let native = Command::new("/usr/bin/which").arg("git").output().unwrap();
        assert!(native.status.success());
        let native = String::from_utf8(native.stdout).unwrap();
        std::fs::write(&program, format!(
            "#!/bin/sh\nfor arg do\n if [ \"$arg\" = fetch ] && [ -f {} ]; then\n  printf 'transfer\\n' >> {}\n  /bin/cat {} >&2\n  exit 128\n fi\ndone\nexec {} \"$@\"\n",
            quote(evidence.to_str().unwrap()), quote(calls.to_str().unwrap()),
            quote(evidence.to_str().unwrap()), quote(native.trim())
        )).unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o700)).unwrap();
        Some(program.clone())
    }).await;
    f.allow("git.fetch").await;
    let before = f.object_store();
    let previous = f.clone_ref("refs/remotes/origin/work");
    let oversized = vec![b'x'; 64 * 1024 + 1];
    type FetchCase<'a> = (&'a [u8], &'a str, Option<&'a str>, Option<u16>);
    let cases: Vec<FetchCase<'_>> = vec![
        (&oversized, "remote_unavailable", Some("unclassified"), None),
        (
            b"fatal: Could not resolve host: secret-host.invalid",
            "remote_unavailable",
            Some("dns"),
            None,
        ),
        (
            b"fatal: Failed to connect to secret-host.invalid",
            "remote_unavailable",
            Some("connect"),
            None,
        ),
        (
            b"fatal: SSL certificate problem: /private/secret-path",
            "remote_unavailable",
            Some("tls"),
            None,
        ),
        (
            b"fatal: Authentication failed for https://user:secret-token@secret-host.invalid/x",
            "remote_unavailable",
            Some("auth"),
            None,
        ),
        (
            b"The requested URL returned error: 401",
            "remote_unavailable",
            Some("auth"),
            Some(401),
        ),
        (
            b"The requested URL returned error: 403",
            "remote_unavailable",
            Some("http"),
            Some(403),
        ),
        (
            b"The requested URL returned error: 403\nAuthentication failed",
            "remote_unavailable",
            Some("auth"),
            Some(403),
        ),
        (
            b"The requested URL returned error: 503",
            "remote_unavailable",
            Some("http"),
            Some(503),
        ),
        (
            b"unfamiliar secret-token /private/secret-path",
            "remote_unavailable",
            Some("unclassified"),
            None,
        ),
        (
            b"Authentication failed\xff",
            "remote_unavailable",
            Some("unclassified"),
            None,
        ),
        (
            b"fatal: couldn't find remote ref refs/heads/work",
            "remote_ref_absent",
            None,
            None,
        ),
        (
            b"error: fsck error in received object",
            "objects_refused",
            None,
            None,
        ),
    ];
    for (index, (text, reason, class, status)) in cases.into_iter().enumerate() {
        std::fs::write(&evidence, text).unwrap();
        let error = f
            .fetch(json!({"ref":"work"}))
            .await
            .unwrap_err()
            .to_string();
        let receipt = f.last(&f.actor).await;
        assert!(error.contains(reason), "{error}");
        assert!(error.contains(&receipt.id), "{error}");
        assert_eq!(receipt.disposition, Disposition::NotCommitted);
        match class {
            Some(class) => {
                assert!(
                    error.contains(&format!("transport_class={class}")),
                    "{error}"
                );
                assert_eq!(receipt.result["transport"]["class"], class);
                assert_eq!(
                    receipt.result["transport"].get("http_status"),
                    status.map(|v| json!(v)).as_ref()
                );
            }
            None => {
                assert!(receipt.result.get("transport").is_none());
                assert!(!error.contains("transport_class="));
            }
        }
        if let Some(status) = status {
            assert!(error.contains(&format!("http_status={status}")), "{error}");
        } else {
            assert!(!error.contains("http_status="), "{error}");
        }
        for secret in [
            "secret-host.invalid",
            "secret-token",
            "/private/secret-path",
            "user:",
        ] {
            assert!(!error.contains(secret));
            assert!(!receipt.result.to_string().contains(secret));
        }
        assert_eq!(f.object_store(), before);
        assert_eq!(f.clone_ref("refs/remotes/origin/work"), previous);
        assert_eq!(
            std::fs::read_to_string(&calls).unwrap().lines().count(),
            index + 1
        );
    }
    std::fs::remove_file(evidence).unwrap();
    let success = f.fetch(json!({"ref":"work"})).await.unwrap();
    assert!(success.get("transport").is_none());
    assert!(f.last(&f.actor).await.result.get("transport").is_none());
}
