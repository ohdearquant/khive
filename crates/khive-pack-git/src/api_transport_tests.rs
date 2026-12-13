use super::*;

fn response(status: u16, headers: &str, body: &[u8]) -> Vec<u8> {
    let mut response = format!("HTTP/2.0 {status} result\r\n{headers}\r\n").into_bytes();
    response.extend_from_slice(body);
    response
}

#[test]
fn a45_244_only_workflow_controls_accept_empty_success_bodies() {
    for status in [201, 202] {
        let bytes = response(status, "", b"");
        assert!(parse_api_response_status(true, bytes.clone(), "secret", true, false).is_err());
        assert_eq!(
            parse_api_response_status(true, bytes, "secret", true, true).unwrap(),
            (status, Value::Null)
        );
        assert!(
            parse_api_response_status(true, response(status, "", b"{"), "secret", true, true)
                .is_err()
        );
        assert!(
            parse_api_response_status(false, response(status, "", b""), "secret", true, true)
                .is_err()
        );
    }
}

fn refusal(failure: ApiFailure) -> ApiRefusal {
    match failure {
        ApiFailure::Refused(record) => record,
        other => panic!("expected a refusal record, got {other:?}"),
    }
}

#[test]
fn explicit_api_refusals_keep_status_and_sanitized_message_without_changing_legacy_errors() {
    for status in [400, 401, 403, 404, 405, 409, 422] {
        for effect in [false, true] {
            let bytes = response(
                status,
                "",
                br#"{"message":"held secret","errors":[{"field":"head","code":"invalid"}]}"#,
            );
            let record = refusal(
                parse_api_response_reported(false, bytes.clone(), "secret", effect).unwrap_err(),
            );
            assert_eq!(record.status(), status);
            assert_eq!(record.message(), Some("held [redacted]: head invalid"));
            assert!(!record.message_cut());
            assert_eq!(
                parse_api_response(false, bytes, "secret", effect),
                Err(RemoteError::Refused)
            );
        }
    }
}

#[test]
fn rate_limits_server_errors_and_partial_successes_never_gain_refusal_evidence() {
    for effect in [false, true] {
        for status in [403, 429] {
            assert_eq!(
                parse_api_response_reported(
                    false,
                    response(
                        status,
                        "X-RateLimit-Remaining: 0\r\nX-RateLimit-Reset: 123\r\n",
                        br#"{"message":"ignored"}"#
                    ),
                    "secret",
                    effect
                ),
                Err(ApiFailure::Remote(RemoteError::RateLimited {
                    reset: Some(123)
                }))
            );
        }
        assert_eq!(
            parse_api_response_reported(
                false,
                response(500, "", br#"{"message":"ignored"}"#),
                "secret",
                effect
            ),
            Err(ApiFailure::Remote(if effect {
                RemoteError::Unknown
            } else {
                RemoteError::Unavailable
            }))
        );
        assert_eq!(
            parse_api_response_reported(true, response(200, "", b"invalid JSON"), "secret", effect),
            Err(ApiFailure::Remote(if effect {
                RemoteError::Unknown
            } else {
                RemoteError::InvalidResponse
            }))
        );
    }
}

#[test]
fn refusal_status_comes_from_the_status_line_not_body_or_other_header() {
    let bytes = response(
        404,
        "X-Status: 422\r\n",
        br#"{"message":"Not Found","status":403}"#,
    );
    let record = refusal(parse_api_response_reported(false, bytes, "secret", false).unwrap_err());
    assert_eq!(record.status(), 404);
    assert_eq!(record.message(), Some("Not Found"));
}

#[test]
fn redirect_and_download_refusals_keep_their_own_status_and_request_credential_rules() {
    for status in [400, 401, 403, 404, 410, 422] {
        let bytes = response(
            status,
            "",
            br#"{"message":"held-credential ghp_other https://name:secret@example.test/x"}"#,
        );
        let redirect =
            refusal(parse_redirect_reported(true, &bytes, "held-credential").unwrap_err());
        assert_eq!(redirect.status(), status);
        assert_eq!(
            redirect.message(),
            Some("[redacted] [redacted] https://[redacted]@example.test/x")
        );
        let (end, start) = header_end(&bytes).unwrap();
        let body = bytes[start..].to_vec();
        let download = refusal(
            parse_download_reported(true, &bytes[..end], body.clone(), body.len() as u64)
                .unwrap_err(),
        );
        assert_eq!(download.status(), status);
        // The signed download host never received the API credential.
        assert_eq!(
            download.message(),
            Some("held-credential [redacted] https://[redacted]@example.test/x")
        );
    }
    let bytes = response(410, "", b"");
    assert_eq!(
        refusal(parse_redirect_reported(true, &bytes, "secret").unwrap_err()).message(),
        None
    );
    assert_eq!(
        parse_redirect_reported(false, &bytes, "secret"),
        Err(ApiFailure::Remote(RemoteError::Unavailable))
    );
}

#[tokio::test]
async fn download_error_message_is_independent_of_the_success_tail_limit_and_never_parses_a_cut_body(
) {
    let body = br#"{"message":"A complete refusal longer than forty bytes is retained."}"#;
    for limit in [0, 1, 10] {
        let bytes = response(404, "", body);
        let (headers, kept, total) = read_by_end(bytes.as_slice(), limit).await.unwrap();
        assert_eq!(kept, body);
        let record = refusal(parse_download_reported(true, &headers, kept, total).unwrap_err());
        assert_eq!(
            record.message(),
            Some("A complete refusal longer than forty bytes is retained.")
        );
    }
    let body = serde_json::to_vec(&json!({"message":"x".repeat(API_RESPONSE_LIMIT+1)})).unwrap();
    let bytes = response(410, "", &body);
    let (headers, kept, total) = read_by_end(bytes.as_slice(), 1).await.unwrap();
    assert_eq!(kept.len(), API_RESPONSE_LIMIT);
    assert!(total > kept.len() as u64);
    let record = refusal(parse_download_reported(true, &headers, kept, total).unwrap_err());
    assert_eq!(record.status(), 410);
    assert_eq!(record.message(), None);
    assert!(!record.message_cut());
    // A spent allowance preserves its previous caller-tail path and typed classification.
    let bytes = response(403, "X-RateLimit-Remaining: 0\r\n", body.as_slice());
    let (headers, kept, total) = read_by_end(bytes.as_slice(), 1).await.unwrap();
    assert_eq!(kept.len(), 1);
    assert_eq!(
        parse_download_reported(true, &headers, kept, total),
        Err(ApiFailure::Remote(RemoteError::RateLimited { reset: None }))
    );
}

struct Legacy;
#[async_trait]
impl RemoteTransport for Legacy {
    async fn api(&self, _token: &str, _request: ApiRequest) -> Result<Value, RemoteError> {
        Err(RemoteError::Refused)
    }
    async fn review_decision(
        &self,
        _token: &str,
        _slug: &str,
        _number: u64,
    ) -> Result<Value, RemoteError> {
        Err(RemoteError::Refused)
    }
    async fn remote_ref(
        &self,
        _token: Option<&str>,
        _remote: &str,
        _branch: &str,
    ) -> Result<Option<String>, RemoteError> {
        Err(RemoteError::Refused)
    }
    async fn push(&self, _token: Option<&str>, _request: PushRequest) -> Result<(), RemoteError> {
        Err(RemoteError::Refused)
    }
    async fn fetch(
        &self,
        _token: Option<&str>,
        _request: FetchRequest,
    ) -> Result<Fetched, RemoteError> {
        Err(RemoteError::Refused)
    }
}

#[tokio::test]
async fn a_transport_with_only_the_published_methods_keeps_its_original_errors() {
    let request = ApiRequest {
        method: "POST",
        path: "repos/o/r/pulls".into(),
        body: None,
    };
    assert_eq!(
        Legacy.api_reported("secret", request).await,
        Err(ApiFailure::Remote(RemoteError::Refused))
    );
    assert_eq!(
        Legacy.review_decision_reported("secret", "o/r", 1).await,
        Err(ApiFailure::Remote(RemoteError::Refused))
    );
    assert_eq!(
        Legacy.viewer_reported("secret").await,
        Err(ApiFailure::Remote(RemoteError::Unavailable))
    );
    assert_eq!(
        Legacy.download_reported("secret", "log".into(), 1).await,
        Err(ApiFailure::Remote(RemoteError::Unavailable))
    );
    fn requires_copy<T: Copy>() {}
    requires_copy::<RemoteError>();
}

#[cfg(unix)]
#[tokio::test]
async fn native_api_and_graphql_read_methods_forward_the_observed_refusal() {
    if crate::test_process::run_in_child() {
        return;
    }
    use std::os::unix::fs::PermissionsExt;
    let _lock = crate::cache::ENV_MUTEX.lock().await;
    struct RestorePath(Option<std::ffi::OsString>);
    impl Drop for RestorePath {
        fn drop(&mut self) {
            if let Some(path) = &self.0 {
                std::env::set_var("PATH", path);
            } else {
                std::env::remove_var("PATH");
            }
        }
    }
    let _restore = RestorePath(std::env::var_os("PATH"));
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("gh");
    std::fs::write(&script,b"#!/bin/sh\n/bin/cat >/dev/null\nprintf 'HTTP/2.0 422 result\\r\\n\\r\\n{\"message\":\"rejected secret\"}'\nexit 1\n").unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::env::set_var("PATH", dir.path());
    let transport = GhTransport::new("git".into());
    let request = || ApiRequest {
        method: "POST",
        path: "repos/o/r/pulls".into(),
        body: Some(json!({"title":"test"})),
    };
    let failures = [
        transport
            .api_reported("secret", request())
            .await
            .unwrap_err(),
        transport.viewer_reported("secret").await.unwrap_err(),
        transport
            .review_decision_reported("secret", "o/r", 1)
            .await
            .unwrap_err(),
    ];
    for failure in failures {
        let record = refusal(failure);
        assert_eq!(record.status(), 422);
        assert_eq!(record.message(), Some("rejected [redacted]"));
    }
    assert_eq!(
        transport.api("secret", request()).await,
        Err(RemoteError::Refused)
    );
}
