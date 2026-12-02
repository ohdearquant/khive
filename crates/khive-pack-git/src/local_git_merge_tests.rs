use super::*;

const TREE: &str = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";
const BLOB: &str = "e69de29bb2d1d6434b8b29ae775ad8c2e48c5391";

fn record(fields: &[&str]) -> Vec<u8> {
    let mut bytes = Vec::new();
    for field in fields {
        bytes.extend_from_slice(field.as_bytes());
        bytes.push(0);
    }
    bytes
}

fn stage(stage: u8, path: &str) -> String {
    format!("100644 {BLOB} {stage}\t{path}")
}

#[test]
fn a_clean_merge_returns_its_tree() {
    let mut output = record(&[TREE, ""]);
    output.extend(record(&[
        "1",
        "notes.txt",
        "Auto-merging",
        "Auto-merging notes.txt\n",
    ]));
    assert_eq!(
        parse_merge_tree(&output, true).unwrap(),
        MergeOutcome::Clean(TREE.into())
    );
    // No messages at all: the tree record and the empty record that ends the stage section.
    assert_eq!(
        parse_merge_tree(&record(&[TREE, ""]), true).unwrap(),
        MergeOutcome::Clean(TREE.into())
    );
}

#[test]
fn a_conflicted_merge_names_every_path_with_its_type() {
    let mut output = record(&[
        TREE,
        &stage(1, "both.txt"),
        &stage(2, "both.txt"),
        &stage(3, "both.txt"),
        &stage(2, "new.txt"),
        &stage(3, "new.txt"),
        &stage(1, "gone.txt"),
        &stage(2, "gone.txt"),
        "",
    ]);
    output.extend(record(&[
        "1",
        "both.txt",
        "Auto-merging",
        "Auto-merging both.txt\n",
    ]));
    output.extend(record(&[
        "1",
        "both.txt",
        "CONFLICT (contents)",
        "CONFLICT (content): Merge conflict in both.txt\n",
    ]));
    output.extend(record(&[
        "1",
        "new.txt",
        "CONFLICT (contents)",
        "CONFLICT (add/add): Merge conflict in new.txt\n",
    ]));
    output.extend(record(&[
        "1",
        "gone.txt",
        "CONFLICT (modify/delete)",
        "CONFLICT (modify/delete): gone.txt deleted in one side and modified in the other.\n",
    ]));
    let MergeOutcome::Conflicted(conflicts) = parse_merge_tree(&output, false).unwrap() else {
        panic!("a conflicted merge must not read as clean");
    };
    let named: Vec<(&str, &str)> = conflicts
        .iter()
        .map(|conflict| (conflict.path.as_str(), conflict.kind.as_str()))
        .collect();
    assert_eq!(
        named,
        [
            ("both.txt", "contents"),
            ("new.txt", "add/add"),
            ("gone.txt", "modify/delete"),
        ]
    );
}

#[test]
fn a_path_only_a_message_names_is_still_listed_and_stages_classify_an_unnamed_one() {
    let mut output = record(&[
        TREE,
        &stage(1, "a.txt"),
        &stage(2, "a.txt"),
        &stage(3, "a.txt"),
        "",
    ]);
    output.extend(record(&[
        "2",
        "old.txt",
        "renamed.txt",
        "CONFLICT (rename/delete)",
        "CONFLICT (rename/delete): old.txt renamed to renamed.txt in one side and deleted in the other.\n",
    ]));
    let MergeOutcome::Conflicted(conflicts) = parse_merge_tree(&output, false).unwrap() else {
        panic!("conflicted");
    };
    let named: Vec<(&str, &str)> = conflicts
        .iter()
        .map(|conflict| (conflict.path.as_str(), conflict.kind.as_str()))
        .collect();
    assert_eq!(
        named,
        [
            ("a.txt", "contents"),
            ("old.txt", "rename/delete"),
            ("renamed.txt", "rename/delete"),
        ]
    );
}

#[test]
fn every_conflicted_path_is_returned_however_many_there_are() {
    let paths: Vec<String> = (0..1500)
        .map(|index| format!("file-{index:04}.txt"))
        .collect();
    let mut fields: Vec<String> = vec![TREE.into()];
    for path in &paths {
        fields.push(stage(2, path));
        fields.push(stage(3, path));
    }
    fields.push(String::new());
    let output = record(&fields.iter().map(String::as_str).collect::<Vec<_>>());
    let MergeOutcome::Conflicted(conflicts) = parse_merge_tree(&output, false).unwrap() else {
        panic!("conflicted");
    };
    assert_eq!(conflicts.len(), paths.len());
    assert!(conflicts.iter().all(|conflict| conflict.kind == "add/add"));
}

#[test]
fn output_of_any_other_shape_refuses_git_failed() {
    let cases: Vec<(Vec<u8>, bool)> = vec![
        (Vec::new(), true),
        (record(&["not-a-tree", ""]), true),
        // The stage section never ends.
        (record(&[TREE]), true),
        (TREE.as_bytes().to_vec(), true),
        (record(&[TREE, "100644 nothex 2\tx", ""]), false),
        (record(&[TREE, &format!("100644 {BLOB} 4\tx"), ""]), false),
        (record(&[TREE, &format!("100644 {BLOB} 2 x"), ""]), false),
        // A message cut short.
        (record(&[TREE, "", "2", "a.txt"]), true),
        (
            record(&[TREE, "", "two", "a.txt", "Auto-merging", "m"]),
            true,
        ),
        // Records after the end.
        ([record(&[TREE, "", ""]), record(&["stray"])].concat(), true),
        // A clean exit that names a conflict, and a conflicted exit that names none.
        (record(&[TREE, &stage(2, "x"), ""]), true),
        (record(&[TREE, ""]), false),
    ];
    for (output, clean) in cases {
        let error = parse_merge_tree(&output, clean).unwrap_err();
        assert_eq!(
            error.code(),
            "git_failed",
            "{:?}",
            String::from_utf8_lossy(&output)
        );
    }
}
