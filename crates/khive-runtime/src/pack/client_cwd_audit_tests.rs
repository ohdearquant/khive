use super::{bounded_client_cwd, CLIENT_CWD_MAX_BYTES};

#[test]
fn a_short_path_is_kept_whole_and_not_marked_cut() {
    let value = bounded_client_cwd("/home/dev/scratch");
    assert_eq!(value["path"], "/home/dev/scratch");
    assert_eq!(value["cut"], false);
}

#[test]
fn control_format_and_separator_characters_are_removed() {
    let value = bounded_client_cwd("/home/dev\n/a\u{1b}[31m\u{202e}b\u{2028}c\u{2029}d");
    assert_eq!(value["path"], "/home/dev/a[31mbcd");
    assert_eq!(value["cut"], false);
}

#[test]
fn accented_and_cjk_names_are_kept() {
    let value = bounded_client_cwd("/home/dév/项目");
    assert_eq!(value["path"], "/home/dév/项目");
}

#[test]
fn a_long_path_is_cut_on_a_character_boundary_and_marked_cut() {
    // 'é' is two bytes, so a 1-byte prefix puts the byte limit inside a character.
    let raw = format!("/{}", "é".repeat(CLIENT_CWD_MAX_BYTES));
    let value = bounded_client_cwd(&raw);
    let path = value["path"].as_str().expect("path is a string");
    assert_eq!(path.len(), CLIENT_CWD_MAX_BYTES - 1);
    assert!(raw.starts_with(path));
    assert_eq!(value["cut"], true);
}

#[test]
fn a_path_of_exactly_the_limit_is_not_cut() {
    let raw = "a".repeat(CLIENT_CWD_MAX_BYTES);
    let value = bounded_client_cwd(&raw);
    assert_eq!(
        value["path"].as_str().map(str::len),
        Some(CLIENT_CWD_MAX_BYTES)
    );
    assert_eq!(value["cut"], false);
}

#[test]
fn a_long_path_stops_at_the_first_retained_character_that_will_not_fit() {
    let prefix = "a".repeat(CLIENT_CWD_MAX_BYTES - 1);
    let removed = "\n\u{202e}\u{2028}\u{2029}";
    let witness = 'é';
    let input = format!("{prefix}{removed}{witness}{}", "x".repeat(128 * 1024));
    let expected = serde_json::json!({ "path": prefix, "cut": true });
    assert_eq!(bounded_client_cwd(&input), expected);

    let mut visited = 0;
    let chars = input.chars().inspect(|_| visited += 1);
    assert_eq!(super::client_cwd_prefix(chars), expected);
    assert_eq!(visited, prefix.len() + removed.chars().count() + 1);
}

#[test]
fn ignored_characters_after_an_exact_fit_do_not_mark_it_cut() {
    let expected = "a".repeat(CLIENT_CWD_MAX_BYTES);
    let input = format!("{expected}\n\u{202e}\u{2028}\u{2029}");
    assert_eq!(
        bounded_client_cwd(&input),
        serde_json::json!({ "path": expected, "cut": false })
    );
}

#[test]
fn public_audit_docs_name_the_current_limit_and_filtered_categories() {
    let doc = include_str!("../../../khive-gate/docs/api/audit-events.md");
    let section = doc
        .split_once("## Client working directory (anonymous rows)")
        .unwrap()
        .1;
    assert!(section.contains(&format!("to {CLIENT_CWD_MAX_BYTES} bytes")));
    for category in [
        "control (`Cc`)",
        "format (`Cf`)",
        "line separator (`Zl`)",
        "paragraph separator (`Zp`)",
    ] {
        assert!(section.contains(category), "{category}");
    }
}
