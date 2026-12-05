use super::*;

#[test]
fn native_causes_are_closed_and_http_status_is_independent_of_class() {
    for (text, class, status) in [
        ("fatal: unable to access 'https://hidden.invalid/x': Could not resolve host: hidden.invalid", "dns", None),
        ("fatal: Failed to connect to hidden.invalid port 443: Connection refused", "connect", None),
        ("fatal: SSL certificate problem: unable to get local issuer certificate", "tls", None),
        ("fatal: Authentication failed for 'https://user:synthetic-secret@hidden.invalid/private'", "auth", None),
        ("fatal: The requested URL returned error: 401", "auth", Some(401)),
        ("fatal: The requested URL returned error: 403", "http", Some(403)),
        ("fatal: The requested URL returned error: 403\nAuthentication failed", "auth", Some(403)),
        ("fatal: The requested URL returned error: 503", "http", Some(503)),
        ("fatal: unfamiliar error at /private/path", "unclassified", None),
        ("Could not resolve host: hidden.invalid\nSSL certificate problem: bad certificate", "unclassified", None),
        ("Authentication failed\nThe requested URL returned error: 503", "unclassified", Some(503)),
        ("The requested URL returned error: 401\nThe requested URL returned error: 503", "unclassified", None),
        ("The requested URL returned error: 200", "unclassified", None),
        ("The requested URL returned error: 5030", "unclassified", None),
        ("timeout spawn io tls http auth dns 503", "unclassified", None),
    ] {
        let actual = classify(text.as_bytes());
        assert_eq!(actual.class().as_str(), class, "{text}");
        assert_eq!(actual.http_status(), status, "{text}");
        let safe = format!("{actual:?}");
        for secret in ["hidden.invalid", "synthetic-secret", "/private/path", "user:"] {
            assert!(!safe.contains(secret), "{safe}");
        }
    }
    assert_eq!(
        classify(b"Authentication failed\xff").class(),
        FetchTransportClass::Unclassified
    );
    let mut oversized = b"Authentication failed".to_vec();
    oversized.resize(64 * 1024 + 1, b'x');
    assert_eq!(
        classify(&oversized).class(),
        FetchTransportClass::Unclassified
    );
}

#[test]
fn compatibility_preserves_old_remote_outcomes_and_validates_status_bounds() {
    assert_eq!(FetchDiagnostic::http(401).unwrap().http_status(), Some(401));
    assert_eq!(
        FetchDiagnostic::http(401).unwrap().class(),
        FetchTransportClass::Auth
    );
    for status in [0, 200, 399, 600, u16::MAX] {
        assert!(FetchDiagnostic::http(status).is_none());
        assert!(FetchDiagnostic::new(FetchTransportClass::Auth)
            .with_http_status(status)
            .is_none());
    }
    for error in [
        RemoteError::Refused,
        RemoteError::RateLimited { reset: Some(42) },
        RemoteError::Unavailable,
        RemoteError::Unknown,
        RemoteError::InvalidResponse,
    ] {
        let detailed = FetchFailure::from(error);
        assert_eq!(RemoteError::from(detailed), error);
        if error == RemoteError::Unavailable {
            assert_eq!(detailed, failure(FetchTransportClass::Unclassified));
        } else {
            assert_eq!(detailed, FetchFailure::Remote(error));
        }
    }
}
