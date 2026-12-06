use super::*;
use serde_json::json;

fn record(value: Value) -> ApiRefusal {
    ApiRefusal::from_response(
        422,
        &serde_json::to_vec(&value).unwrap(),
        Some("held-credential"),
    )
}

#[test]
fn selected_message_fields_keep_their_order_and_skip_unselected_data() {
    let result = record(json!({
        "message":"Validation Failed",
        "errors":[{"resource":"PullRequest","message":"A pull request already exists for o:b."}],
        "documentation_url":"https://ignored.test/held-credential", "extra":"not included"
    }));
    assert_eq!(result.status(), 422);
    assert_eq!(
        result.message(),
        Some("Validation Failed: A pull request already exists for o:b.")
    );
    assert!(!result.message_cut());
    let fallback = record(json!({"message":"Validation Failed", "errors":[
        {"resource":"Issue","field":"title","code":"missing_field"}, "second", 7,
        {"message":false}, {"message":"  ","resource":"PullRequest","code":"invalid"}
    ]}));
    assert_eq!(
        fallback.message(),
        Some("Validation Failed: Issue title missing_field; second; PullRequest invalid")
    );
    assert_eq!(
        record(json!({"message":7,"errors":["one","two"]})).message(),
        Some("one; two")
    );
}

#[test]
fn absent_non_json_and_hidden_only_messages_keep_only_the_status() {
    for body in [
        b"".as_slice(),
        b"not json",
        b"null",
        b"[]",
        br#"{"message":5,"errors":[false,7,{}]}"#,
    ] {
        let result = ApiRefusal::from_response(404, body, None);
        assert_eq!(result.status(), 404);
        assert_eq!(result.message(), None);
        assert!(!result.message_cut());
    }
    for text in ["", " \t\n", "\u{200b} \u{200b}"] {
        assert_eq!(record(json!({"message":text})).message(), None);
    }
}

#[test]
fn whitespace_precedes_hidden_removal_and_space_collapse() {
    for (input, expected) in [
        ("\u{200b} hello", "hello"),
        ("a \u{200b} b", "a b"),
        ("a\u{2028}b", "a b"),
        (" a\t\n\u{a0}\u{3000}b ", "a b"),
        ("汉字 café", "汉字 café"),
        ("a\u{202e}\u{7}b", "ab"),
    ] {
        assert_eq!(
            record(json!({"message":input})).message(),
            Some(expected),
            "{input:?}"
        );
    }
}

#[test]
fn redaction_follows_cleaning_and_precedes_the_scalar_bound() {
    let result = record(json!({"message":"held-\u{200b}credential\nheld-credential"}));
    assert_eq!(result.message(), Some("[redacted] [redacted]"));
    // U+034F is a combining mark, which the accepted cleaner deliberately retains.
    assert_eq!(
        record(json!({"message":"held-\u{034f}credential"})).message(),
        Some("held-\u{034f}credential")
    );
    let long = format!("{}held-credential", "汉".repeat(995));
    let result = record(json!({"message":long}));
    assert_eq!(
        result.message().unwrap(),
        format!("{}[reda", "汉".repeat(995))
    );
    assert_eq!(result.message().unwrap().chars().count(), 1000);
    assert!(result.message_cut());
}

#[test]
fn all_platform_token_shapes_and_url_userinfo_are_redacted_without_a_call_credential() {
    let text = "ghp_abc gho_abc ghu_abc ghs_abc ghr_abc github_pat_abc https://name:secret@example.test/path https://user@other.test/x";
    let result = ApiRefusal::from_response(
        403,
        &serde_json::to_vec(&json!({"message":text})).unwrap(),
        None,
    );
    assert_eq!(result.message(),Some("[redacted] [redacted] [redacted] [redacted] [redacted] [redacted] https://[redacted]@example.test/path https://[redacted]@other.test/x"));
    // A longer run without the platform prefix at its beginning is not a platform token.
    assert_eq!(
        record(json!({"message":"prefix_ghp_abc https://example.test/path@keep"})).message(),
        Some("prefix_ghp_abc https://example.test/path@keep")
    );
}

#[test]
fn the_bound_counts_unicode_scalars_and_reports_only_an_actual_cut() {
    for (text, expected, cut) in [
        ("a".repeat(5000), "a".repeat(1000), true),
        ("汉".repeat(1000), "汉".repeat(1000), false),
        ("汉".repeat(1001), "汉".repeat(1000), true),
    ] {
        let result = record(json!({"message":text}));
        assert_eq!(result.message(), Some(expected.as_str()));
        assert_eq!(result.message_cut(), cut);
    }
}

#[test]
fn selection_precedes_cleaning_so_format_only_messages_do_not_select_fallback_fields() {
    assert_eq!(
        record(json!({"errors":[{"message":"\u{200b}","resource":"ignored"}]})).message(),
        None
    );
    assert_eq!(
        record(json!({"message":"\u{200b}","errors":["second"]})).message(),
        Some(": second")
    );
    assert_eq!(
        record(json!({"errors":[{"message":"\u{200b}","resource":"ignored"},"second"]})).message(),
        Some("; second")
    );
}

#[test]
fn overlapping_masks_are_discovered_before_any_replacement_changes_the_text() {
    // Synthetic short markers exercise overlap only; no credential or live response is used.
    for (credential, text, expected) in [
        ("ghp_abc", "ghp_abcdef", "[redacted]"),
        ("abc", "ghp_abcdef", "[redacted]"),
        ("prefix ghp_a", "prefix ghp_abc suffix", "[redacted] suffix"),
        ("def suffix", "ghp_abcdef suffix", "[redacted]"),
        (
            "secret@example",
            "https://name:secret@example.test/path",
            "https://[redacted].test/path",
        ),
        (
            "://name",
            "https://name:secret@example.test/path",
            "https[redacted]@example.test/path",
        ),
        (
            "ghp_a",
            "https://ghp_abcdef@example.test/path",
            "https://[redacted]@example.test/path",
        ),
        ("aa", "aaaaa", "[redacted]"),
        ("aba", "ababa", "[redacted]"),
        ("汉汉", "汉汉汉", "[redacted]"),
    ] {
        let body = serde_json::to_vec(&json!({"message":text})).unwrap();
        let result = ApiRefusal::from_response(422, &body, Some(credential));
        assert_eq!(
            result.message(),
            Some(expected),
            "{credential:?} / {text:?}"
        );
        assert!(!result.message_cut());
    }
}

#[test]
fn exact_match_prefix_links_preserve_nonmatches_and_handle_long_repeated_overlap() {
    for (credential, text, expected) in [
        ("ababac", "abababac tail", "ab[redacted] tail"),
        ("abac", "ababab tail", "ababab tail"),
        ("longer than body", "short", "short"),
        ("", "ordinary text", "ordinary text"),
    ] {
        let body = serde_json::to_vec(&json!({"message":text})).unwrap();
        assert_eq!(
            ApiRefusal::from_response(403, &body, Some(credential)).message(),
            Some(expected)
        );
    }
    let credential = "a".repeat(4096);
    let body = serde_json::to_vec(&json!({"message":"a".repeat(16384)})).unwrap();
    assert_eq!(
        ApiRefusal::from_response(403, &body, Some(&credential)).message(),
        Some("[redacted]")
    );
}
