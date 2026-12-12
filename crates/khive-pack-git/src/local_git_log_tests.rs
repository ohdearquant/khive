use super::{message_body, metadata, objects, MAX_BLOB_WHOLE_BYTES};

const FIRST: &str = "0123456789abcdef0123456789abcdef01234567";
const SECOND: &str = "abcdef0123456789abcdef0123456789abcdef01";

fn pretty(sha: &str, subject: &str) -> Vec<u8> {
    let value = format!("{sha}\nAuthor\nauthor@example.invalid\n2026-01-02T03:04:05+00:00\n2026-01-02T03:04:05+00:00\n{subject}");
    let mut bytes = format!("log size {}\n", value.len()).into_bytes();
    bytes.extend_from_slice(value.as_bytes());
    bytes.push(0);
    bytes
}

fn object(sha: &str, content: &[u8]) -> Vec<u8> {
    let mut bytes = format!("{sha} commit {}\n", content.len()).into_bytes();
    bytes.extend_from_slice(content);
    bytes.push(b'\n');
    bytes
}

#[test]
fn byte_framed_messages_keep_nul_newlines_unicode_and_ordered_parents() {
    let mut page = pretty(FIRST, "one\0untrusted");
    page.extend(pretty(SECOND, "two"));
    let mut entries = metadata(&page, 2).unwrap();
    let first = format!("tree {FIRST}\n\nsubject\n\nline α\n\0not a delimiter\n\n");
    let second = format!("tree {FIRST}\nparent {SECOND}\nparent {FIRST}\n\nsubject\n");
    let mut bytes = object(FIRST, first.as_bytes());
    bytes.extend(object(SECOND, second.as_bytes()));
    objects(&bytes, &mut entries, true).unwrap();
    assert_eq!(entries[0].subject, "one\0untrusted");
    assert!(entries[0].parents.is_empty());
    assert_eq!(
        entries[0].body.as_deref(),
        Some("line α\n\0not a delimiter\n\n")
    );
    assert_eq!(entries[1].parents, [SECOND, FIRST]);
    assert_eq!(entries[1].body.as_deref(), Some(""));
    let mut without = metadata(&page, 2).unwrap();
    objects(&bytes, &mut without, false).unwrap();
    assert!(serde_json::to_value(&without).unwrap()[0]
        .get("body")
        .is_none());
    assert_eq!(without[1].parents, entries[1].parents);
}

#[test]
fn full_body_has_git_paragraph_semantics_without_c_string_truncation() {
    for (message, expected) in [
        ("", ""),
        ("subject", ""),
        ("subject\n", ""),
        (
            "\n \t\nsubject\ncontinued subject\n\n\nbody\n\n",
            "body\n\n",
        ),
        ("subject\n \r\nbody\nlast", "body\nlast"),
        ("subject\n\n\0first\n最後\n", "\0first\n最後\n"),
        ("sub\0ject\n\nwhole body", "whole body"),
        ("subject\n\n\u{c}\nbody\n", "\u{c}\nbody\n"),
        ("subject\n\u{c}\nbody\n", ""),
        ("subject\n\n\u{b}\nbody\n", "\u{b}\nbody\n"),
        ("subject\n\u{b}\nbody\n", ""),
    ] {
        assert_eq!(message_body(message), expected, "{message:?}");
    }
}

#[test]
fn malformed_metadata_never_becomes_a_partial_page() {
    let good = pretty(FIRST, "subject");
    assert_eq!(metadata(&good, 1).unwrap().len(), 1);
    let mut bad_utf8 = good.clone();
    *bad_utf8.iter_mut().find(|byte| **byte == b'A').unwrap() = 0xff;
    let cases = [
        b"not a frame\n".to_vec(),
        b"log size -1\n".to_vec(),
        b"log size 1\nx\0".to_vec(),
        good[..good.len() - 1].to_vec(),
        [good.as_slice(), b"extra"].concat(),
        bad_utf8,
        pretty("not-an-object-id", "subject"),
    ];
    for bytes in cases {
        assert_eq!(metadata(&bytes, 1).unwrap_err().code(), "git_failed");
    }
    assert_eq!(metadata(&good, 0).unwrap_err().code(), "git_failed");
    let oversized = format!("log size {}\n", MAX_BLOB_WHOLE_BYTES + 1);
    assert_eq!(
        metadata(oversized.as_bytes(), 1).unwrap_err().code(),
        "output_limit"
    );
}

#[test]
fn malformed_object_frames_refuse_even_without_bodies() {
    let good = object(
        FIRST,
        format!("tree {FIRST}\n\nsubject\n\nbody\n").as_bytes(),
    );
    let mut control = metadata(&pretty(FIRST, "subject"), 1).unwrap();
    objects(&good, &mut control, false).unwrap();
    for bytes in [
        object(SECOND, b"tree ignored\n\nbody"),
        format!("{FIRST} blob 0\n\n").into_bytes(),
        format!("{FIRST} commit 2 extra\n\n\n\n").into_bytes(),
        good[..good.len() - 1].to_vec(),
        [good.as_slice(), b"extra"].concat(),
        object(FIRST, b"no header delimiter"),
        object(FIRST, b"parent not-an-id\n\nsubject"),
        object(FIRST, b"parent \xff\n\nsubject"),
    ] {
        let mut entries = metadata(&pretty(FIRST, "subject"), 1).unwrap();
        assert_eq!(
            objects(&bytes, &mut entries, false).unwrap_err().code(),
            "git_failed"
        );
    }
    let oversized = format!("{FIRST} commit {}\n", MAX_BLOB_WHOLE_BYTES + 1);
    assert_eq!(
        objects(oversized.as_bytes(), &mut control, true)
            .unwrap_err()
            .code(),
        "output_limit"
    );
}

#[test]
fn omitted_raw_non_utf8_messages_preserve_pretty_subjects_and_parent_ids() {
    for (encoding, subject, message) in [
        ("", "subject", b"subject\n\ninvalid \xff body\n".as_slice()),
        (
            "encoding ISO-8859-1\n",
            "café",
            b"caf\xe9\n\nm\xe9moire\n".as_slice(),
        ),
    ] {
        let mut content = format!("tree {FIRST}\nparent {SECOND}\n{encoding}\n").into_bytes();
        content.extend_from_slice(message);
        let raw = object(FIRST, &content);
        let page = pretty(FIRST, subject);
        let mut omitted = metadata(&page, 1).unwrap();
        objects(&raw, &mut omitted, false).unwrap();
        assert_eq!(omitted[0].subject, subject);
        assert_eq!(omitted[0].parents, [SECOND]);
        assert!(serde_json::to_value(&omitted).unwrap()[0]
            .get("body")
            .is_none());
        let mut included = metadata(&page, 1).unwrap();
        assert_eq!(
            objects(&raw, &mut included, true).unwrap_err().code(),
            "git_failed"
        );
    }
}
