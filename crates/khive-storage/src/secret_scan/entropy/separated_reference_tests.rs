use super::super::known_patterns::PREFIX_DETECTORS;
use super::super::{check, scan};
use super::*;

/// Sixty-two distinct ASCII letters and digits, built at run time so no credential-shaped
/// literal sits in the source.
fn dense(len: usize, offset: usize) -> String {
    let alphabet: Vec<char> = ('A'..='Z').chain('a'..='z').chain('0'..='9').collect();
    (0..len)
        .map(|i| alphabet[(i * 7 + offset) % alphabet.len()])
        .collect()
}

const FORM_REFERENCES: &[&str] = &[
    "form:BRANCH-48@exclusive",
    "form:BRANCH-49@exclusive",
    "form:BRANCH-48@exclusive/item:1:applicant",
];

#[test]
fn a_form_reference_reaches_the_threshold_only_with_its_separators() {
    // The case is live: as one token the reference scores at or over the threshold, and the
    // same characters without the separators do not.
    let whole = FORM_REFERENCES[0];
    assert!(whole.len() >= MIN_ENTROPY_LEN);
    assert!(shannon_entropy(whole.as_bytes()) >= ENTROPY_THRESHOLD);
    let joined: String = whole.split([':', '@']).collect();
    assert!(shannon_entropy(joined.as_bytes()) < ENTROPY_THRESHOLD);
    for reference in FORM_REFERENCES {
        assert!(is_low_entropy_form_reference(reference));
    }
}

#[test]
fn form_reference_parts_preserve_caller_supplied_fields() {
    for (key, expected) in [
        (
            "form:permit@current/section:cover page",
            ["permit", "current", "", "cover page"],
        ),
        (
            "form:permit@current/item:1:applicant",
            ["permit", "current", "1", "applicant"],
        ),
        (
            "form:permit@current/rule:2:attach a copy",
            ["permit", "current", "2", "attach a copy"],
        ),
        (
            "form:permit@current/subject:filing party",
            ["permit", "current", "", "filing party"],
        ),
    ] {
        assert_eq!(form_reference_parts(key), Some(expected));
    }
}

#[test]
fn a_form_reference_beside_a_key_label_is_admitted() {
    for reference in FORM_REFERENCES {
        for content in [
            format!("{{\"form_key\":\"{reference}\"}}"),
            format!("{{\"key\":\"{reference}\"}}"),
            format!("form_key: {reference}"),
            format!("form_key={reference}"),
            format!("the key is {reference}"),
        ] {
            assert!(check(&content).is_ok(), "{content}: {:?}", scan(&content));
        }
    }
}

#[test]
fn a_url_with_a_password_in_its_authority_still_refuses() {
    let password = dense(32, 3);
    for content in [
        format!("password https://deploy:{password}@example.com/repo"),
        format!("clone https://deploy:{password}@example.com/repo"),
        format!("{{\"key\":\"https://deploy:{password}@example.com/repo\"}}"),
    ] {
        // Inside a JSON value the whole-token score reaches the value first; either way the
        // credential refuses.
        let found = scan(&content).unwrap_or_else(|| panic!("admitted: {content}"));
        assert!(
            found.detector == "url-userinfo" || found.detector == "high-entropy-token",
            "{content}: {}",
            found.detector
        );
    }
}

#[test]
fn an_id_and_secret_pair_refuses_when_the_secret_part_does() {
    let secret = dense(MIN_ENTROPY_LEN + 8, 11);
    assert!(is_high_entropy_part(&secret));
    for content in [
        format!("key svc-reader:{secret}"),
        format!("key {secret}:svc-reader"),
        format!("key {secret}@svc.example"),
        format!("key svc:reader@{secret}"),
        format!("{{\"api_key\":\"svc-reader:{secret}\"}}"),
    ] {
        let found = scan(&content).unwrap_or_else(|| panic!("admitted: {content}"));
        assert_eq!(found.detector, "high-entropy-token", "{content}");
    }
}

#[test]
fn a_dense_part_broken_by_punctuation_refuses_through_the_part_score() {
    // No alphanumeric run reaches MIN_ENTROPY_LEN, so the per-run check passes it; the
    // part after `:` is long and dense, so the part score refuses it.
    let secret = format!("{}/{}+{}", dense(12, 1), dense(12, 20), dense(8, 40));
    assert!(secret
        .split(|c: char| !c.is_ascii_alphanumeric())
        .all(|run| run.len() < MIN_ENTROPY_LEN));
    assert!(is_high_entropy_part(&secret));
    for content in [
        format!("key svc-reader:{secret}"),
        format!("key {secret}@svc.example"),
    ] {
        let found = scan(&content).unwrap_or_else(|| panic!("admitted: {content}"));
        assert_eq!(found.detector, "high-entropy-token", "{content}");
    }
}

/// Uppercase letters and digits, the alphabet every prefix detector accepts.
fn dense_upper(len: usize, offset: usize) -> String {
    let alphabet: Vec<char> = ('A'..='Z').chain('0'..='9').collect();
    (0..len)
        .map(|i| alphabet[(i * 5 + offset) % alphabet.len()])
        .collect()
}

#[test]
fn every_known_provider_format_refuses_beside_a_separator() {
    for (index, (detector, prefix, min_len)) in PREFIX_DETECTORS.iter().enumerate() {
        let value = format!("{prefix}{}", dense_upper(min_len - prefix.len() + 4, index));
        // The fixture is a live value on its own before a separator is put beside it.
        assert_eq!(
            scan(&value).map(|found| found.detector),
            Some(*detector),
            "{value}"
        );
        for content in [
            format!("acct:{value}"),
            format!("{value}@acct"),
            format!("key acct:{value}"),
            format!("key {value}@acct"),
        ] {
            let found = scan(&content).unwrap_or_else(|| panic!("admitted: {content}"));
            assert!(
                found.detector == *detector || found.detector == "high-entropy-token",
                "{content}: {}",
                found.detector
            );
        }
    }
}
