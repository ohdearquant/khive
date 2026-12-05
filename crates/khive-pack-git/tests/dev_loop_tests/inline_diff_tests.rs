const A34_OUTPUT: &str = r#"
case "$*" in
  *" diff-tree -p "*)
    previous=
    repo=
    for argument do
      if [ "$previous" = -C ]; then repo=$argument; break; fi
      previous=$argument
    done
    exec /bin/cat "$repo/../inline-patch";;
  *" diff-tree --numstat "*) printf '1\t0\ta.txt\n'; exit 0;;
esac
"#;

fn a34_without_receipt(mut value: Value) -> Value {
    value.as_object_mut().unwrap().remove("receipt_id");
    value
}

fn a34_workspace(f: &Fixture) -> Value {
    json!({
        "refs": f.git_bytes(&["show-ref"]),
        "index": std::fs::read(f.repo.join(".git/index")).unwrap(),
        "status": f.git_bytes(&["status", "--porcelain=v1", "-z"]),
        "a": std::fs::read(f.repo.join("a.txt")).unwrap(),
        "removed": std::fs::read(f.repo.join("removed.txt")).unwrap(),
    })
}

fn a34_clear_argv(f: &Fixture) {
    std::fs::write(f.dir.path().join("git-argv.log"), "").unwrap();
}

fn a34_assert_diff_work(argv: &[String]) {
    for option in [" diff-tree -p ", " diff-tree --numstat "] {
        let calls: Vec<_> = argv.iter().filter(|line| line.contains(option)).collect();
        assert_eq!(calls.len(), 1, "{argv:?}");
        for flag in [
            "--no-ext-diff",
            "--no-textconv",
            "--no-color",
            "--no-renames",
        ] {
            assert!(calls[0].contains(flag), "{argv:?}");
        }
    }
}

#[tokio::test]
#[serial_test::serial(git_dev_loop_env)]
async fn a34_inline_diff_preserves_native_blob_numstat_receipts_and_work_for_both_kinds() {
    if crate::test_process::run_in_child() {
        return;
    }
    let f = Fixture::with_program(":").await;
    let base_tree = f
        .call("git.checkout", json!({"repo":f.repo,"ref":f.base}))
        .await["tree"]
        .clone();
    std::fs::write(f.repo.join("a.txt"), b"new\nsecond\n").unwrap();
    std::fs::write(f.repo.join("binary"), b"\0new binary\xff").unwrap();
    f.git_bytes(&["add", "--", "a.txt", "binary"]);
    f.git_bytes(&["commit", "-q", "-m", "inline diff head"]);
    let head = f.git_text(&["rev-parse", "HEAD"]);
    let head_tree = f
        .call("git.checkout", json!({"repo":f.repo,"ref":head}))
        .await["tree"]
        .clone();
    std::fs::write(f.repo.join("a.txt"), b"staged residue\n").unwrap();
    f.git_bytes(&["add", "--", "a.txt"]);
    std::fs::write(f.repo.join("a.txt"), b"unstaged residue\n").unwrap();
    std::fs::write(f.repo.join("untracked"), b"untouched\n").unwrap();
    let before = a34_workspace(&f);
    for (kind, base, target, oracle_base, oracle_head) in [
        (
            "commits",
            json!(f.base),
            json!(head),
            f.base.clone(),
            head.clone(),
        ),
        (
            "trees",
            base_tree,
            head_tree,
            f.git_text(&["rev-parse", &format!("{}^{{tree}}", f.base)]),
            f.git_text(&["rev-parse", &format!("{head}^{{tree}}")]),
        ),
    ] {
        let oracle = f.git_bytes(&[
            "diff-tree",
            "-p",
            "--no-ext-diff",
            "--no-textconv",
            "--no-color",
            "--no-renames",
            &oracle_base,
            &oracle_head,
        ]);
        let text = std::str::from_utf8(&oracle).unwrap();
        assert!(text.contains("Binary files "), "{text}");
        let params = json!({"repo":f.repo,"input_kind":kind,"base":base,"head":target});
        a34_clear_argv(&f);
        let omitted = f.call("git.diff", params.clone()).await;
        let omitted_argv = f.program_argv();
        a34_assert_diff_work(&omitted_argv);
        assert_eq!(omitted.as_object().unwrap().len(), 5);
        assert_eq!(f.blob(omitted["diff"].as_str().unwrap()).await, oracle);
        assert_eq!(
            omitted["summary"],
            json!({"files":2,"additions":2,"deletions":1})
        );
        let old_receipt = f.success_receipt(&omitted).await;
        assert_eq!(
            old_receipt["inputs"],
            json!({"input_kind":kind,"base":base,"head":target})
        );
        for enabled in [false, true] {
            let mut params = params.clone();
            params["inline"] = json!(enabled);
            a34_clear_argv(&f);
            let result = f.call("git.diff", params).await;
            let argv = f.program_argv();
            a34_assert_diff_work(&argv);
            assert_eq!(
                argv.len(),
                omitted_argv.len(),
                "inline must add no Git work"
            );
            assert_eq!(result["diff"], omitted["diff"]);
            assert_eq!(result["summary"], omitted["summary"]);
            assert_eq!(f.blob(result["diff"].as_str().unwrap()).await, oracle);
            if enabled {
                assert_eq!(result.as_object().unwrap().len(), 11);
                assert_eq!(result["text"], text);
                assert_eq!(result["text_bytes"], oracle.len());
                assert_eq!(result["text_total_bytes"], oracle.len());
                assert_eq!(result["text_truncated"], false);
                assert_eq!(result["text_altered"], false);
                assert_eq!(result["trust"], "untrusted");
            } else {
                assert_eq!(
                    a34_without_receipt(result.clone()),
                    a34_without_receipt(omitted.clone())
                );
            }
            f.success_receipt(&result).await;
        }
        assert_eq!(
            f.receipt(omitted["receipt_id"].as_str().unwrap()).await,
            old_receipt
        );
    }
    assert_eq!(a34_workspace(&f), before);
    assert_eq!(
        std::fs::read(f.repo.join("untracked")).unwrap(),
        b"untouched\n"
    );
    assert_eq!(f.resolver_count(), 0);
}

#[tokio::test]
#[serial_test::serial(git_dev_loop_env)]
async fn a34_empty_native_diff_has_empty_inline_text_and_zero_counts() {
    if crate::test_process::run_in_child() {
        return;
    }
    let f = Fixture::with_program(":").await;
    let result = f
        .call(
            "git.diff",
            json!({"repo":f.repo,"input_kind":"commits","base":f.base,"head":f.base,"inline":true}),
        )
        .await;
    assert_eq!(result["text"], "");
    assert_eq!(result["text_bytes"], 0);
    assert_eq!(result["text_total_bytes"], 0);
    assert_eq!(result["text_truncated"], false);
    assert_eq!(result["text_altered"], false);
    assert_eq!(result["trust"], "untrusted");
    assert_eq!(
        result["summary"],
        json!({"files":0,"additions":0,"deletions":0})
    );
    assert!(f.blob(result["diff"].as_str().unwrap()).await.is_empty());
    a34_assert_diff_work(&f.program_argv());
    f.success_receipt(&result).await;
}

#[tokio::test]
#[serial_test::serial(git_dev_loop_env)]
async fn a34_inline_diff_boundary_cleaning_and_counts_use_the_complete_captured_output() {
    if crate::test_process::run_in_child() {
        return;
    }
    let f = Fixture::with_program(A34_OUTPUT).await;
    let cleaned = "alpha\nred\tend\u{fffd}\n";
    let cases = [
        (
            "small",
            b"one\n\ttwo\n".to_vec(),
            "one\n\ttwo\n".into(),
            9,
            false,
            false,
        ),
        (
            "exact bound",
            vec![b'a'; 16_384],
            "a".repeat(16_384),
            16_384,
            false,
            false,
        ),
        (
            "crossing character",
            format!("{}éZ", "a".repeat(16_383)).into_bytes(),
            "a".repeat(16_383),
            16_386,
            true,
            false,
        ),
        (
            "large",
            vec![b'a'; 20_000],
            "a".repeat(16_384),
            20_000,
            true,
            false,
        ),
        (
            "BOM alone",
            b"\xef\xbb\xbfplain".to_vec(),
            "plain".into(),
            5,
            false,
            true,
        ),
        (
            "CRLF alone",
            b"plain\r\n".to_vec(),
            "plain\n".into(),
            6,
            false,
            true,
        ),
        (
            "invalid and terminal bytes",
            b"\xef\xbb\xbfalpha\r\n\x1b[31mred\x1b[0m\t\x07end\xff\n".to_vec(),
            cleaned.into(),
            cleaned.len(),
            false,
            true,
        ),
        (
            "hidden format",
            "left\u{202e}right\n".as_bytes().to_vec(),
            "leftright\n".into(),
            10,
            false,
            true,
        ),
        (
            "clean before cutting",
            format!("\u{1b}[31m{}", "a".repeat(16_384)).into_bytes(),
            "a".repeat(16_384),
            16_384,
            false,
            true,
        ),
        (
            "altered beyond prefix",
            format!("{}\u{1b}[31m", "a".repeat(20_000)).into_bytes(),
            "a".repeat(16_384),
            20_000,
            true,
            true,
        ),
    ];
    let before = a34_workspace(&f);
    for (label, raw, expected, total, truncated, altered) in cases {
        std::fs::write(f.dir.path().join("inline-patch"), &raw).unwrap();
        a34_clear_argv(&f);
        let result = f.call("git.diff", json!({"repo":f.repo,"input_kind":"commits","base":f.base,"head":f.base,"inline":true})).await;
        assert_eq!(result["text"], expected, "{label}");
        assert_eq!(result["text_bytes"], expected.len(), "{label}");
        assert_eq!(result["text_total_bytes"], total, "{label}");
        assert_eq!(result["text_truncated"], truncated, "{label}");
        assert_eq!(result["text_altered"], altered, "{label}");
        assert_eq!(result["trust"], "untrusted");
        assert_eq!(
            f.blob(result["diff"].as_str().unwrap()).await,
            raw,
            "{label}"
        );
        assert_eq!(
            result["summary"],
            json!({"files":1,"additions":1,"deletions":0})
        );
        a34_assert_diff_work(&f.program_argv());
        f.success_receipt(&result).await;
    }
    assert_eq!(a34_workspace(&f), before);
}

#[tokio::test]
#[serial_test::serial(git_dev_loop_env)]
async fn a34_inline_diff_invalid_flags_and_unknown_keys_refuse_before_git_or_blob_work() {
    if crate::test_process::run_in_child() {
        return;
    }
    let f = Fixture::with_program(":").await;
    let help = f.registry.describe_verb("git.diff").unwrap();
    assert_eq!(
        help["input_schema"]["properties"]["inline"]["type"],
        "boolean"
    );
    assert_eq!(
        help["input_schema"]["properties"]["inline"]["default"],
        false
    );
    assert_eq!(help["input_schema"]["additionalProperties"], false);
    let before = a34_workspace(&f);
    for kind in ["commits", "trees"] {
        for invalid in [
            Value::Null,
            json!(0),
            json!(1),
            json!("true"),
            json!([]),
            json!({}),
        ] {
            let error = f.err("git.diff", json!({"repo":f.repo,"input_kind":kind,"base":"not-a-ref-or-blob","head":"not-a-ref-or-blob","inline":invalid})).await;
            assert!(error.contains("invalid_params"), "{error}");
            assert!(f.program_argv().is_empty(), "{:?}", f.program_argv());
        }
        let error = f.err("git.diff", json!({"repo":f.repo,"input_kind":kind,"base":"not-a-ref-or-blob","head":"not-a-ref-or-blob","inline":true,"text_bytes":1})).await;
        assert!(error.contains("invalid_params"), "{error}");
        assert!(f.program_argv().is_empty(), "{:?}", f.program_argv());
    }
    assert_eq!(a34_workspace(&f), before);
    assert_eq!(f.resolver_count(), 0);
    let result = f
        .call(
            "git.diff",
            json!({"repo":f.repo,"input_kind":"commits","base":f.base,"head":f.base,"inline":true}),
        )
        .await;
    assert_eq!(result["text"], "");
    a34_assert_diff_work(&f.program_argv());
}

#[tokio::test]
#[serial_test::serial(git_dev_loop_env)]
async fn a34_inline_diff_does_not_bypass_the_64_mib_git_output_limit() {
    if crate::test_process::run_in_child() {
        return;
    }
    let f = Fixture::with_program(A34_OUTPUT).await;
    std::fs::File::create(f.dir.path().join("inline-patch"))
        .unwrap()
        .set_len(64 * 1024 * 1024 + 1)
        .unwrap();
    let before = a34_workspace(&f);
    for enabled in [false, true] {
        a34_clear_argv(&f);
        let error = f.err("git.diff", json!({"repo":f.repo,"input_kind":"commits","base":f.base,"head":f.base,"inline":enabled})).await;
        assert!(error.contains("output_limit"), "{error}");
        let receipt = f.refusal_receipt(&error).await;
        assert_eq!(receipt["reason"], "output_limit");
        assert!(receipt["result"].get("diff").is_none());
        assert!(receipt["result"].get("text").is_none());
        let argv = f.program_argv();
        assert_eq!(
            argv.iter()
                .filter(|line| line.contains(" diff-tree -p "))
                .count(),
            1
        );
        assert!(!argv
            .iter()
            .any(|line| line.contains(" diff-tree --numstat ")));
    }
    assert_eq!(a34_workspace(&f), before);
}
