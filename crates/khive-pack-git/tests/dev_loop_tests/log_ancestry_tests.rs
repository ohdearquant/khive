fn a35_commit(f: &Fixture, parents: &[&str], message: &[u8]) -> String {
    a35_encoded_commit(f, parents, None, message)
}

fn a35_encoded_commit(
    f: &Fixture,
    parents: &[&str],
    encoding: Option<&str>,
    message: &[u8],
) -> String {
    let tree = f.git_text(&["rev-parse", "HEAD^{tree}"]);
    let mut content = format!("tree {}\n", tree.trim());
    for parent in parents {
        content.push_str(&format!("parent {parent}\n"));
    }
    content.push_str("author Log Author <log@example.invalid> 1700000000 +0130\ncommitter Log Committer <commit@example.invalid> 1700000100 -0700\n");
    if let Some(encoding) = encoding {
        content.push_str(&format!("encoding {encoding}\n"));
    }
    content.push('\n');
    let mut content = content.into_bytes();
    content.extend_from_slice(message);
    String::from_utf8(
        output(
            command(
                &f.git,
                &f.repo,
                &[
                    "hash-object",
                    "--literally",
                    "-t",
                    "commit",
                    "-w",
                    "--stdin",
                ],
                true,
            ),
            Some(&content),
        )
        .stdout,
    )
    .unwrap()
    .trim()
    .to_owned()
}

fn a35_program(f: &Fixture, prelude: &str) {
    executable(
        &f.dir.path().join("recording-git"),
        &format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> {}\n{prelude}\nexec {} \"$@\"\n",
            quoted(&f.dir.path().join("git-argv.log")),
            quoted(&f.git),
        ),
    );
}

#[tokio::test]
#[serial_test::serial(git_dev_loop_env)]
async fn a35_log_parents_and_full_bodies_preserve_legacy_metadata_and_default_omission() {
    if crate::test_process::run_in_child() {
        return;
    }
    let f = Fixture::new(true, true).await;
    f.policy("git.log", "allow").await;
    let root = a35_commit(&f, &[], b"");
    let child = a35_commit(
        &f,
        &[&root],
        "subject\ncontinued subject\n\nline α\n最後\n\n".as_bytes(),
    );
    let merge = a35_commit(&f, &[&child, &f.base], b"merge\n\nbody\0with NUL\n\n");
    let with = f
        .call(
            "git.log",
            json!({"repo":f.repo,"ref":merge,"body":true,"limit":50}),
        )
        .await;
    assert_eq!(with["ref"], merge);
    assert_eq!(with["truncated"], false);
    assert_eq!(with["trust"], "untrusted");
    let commits = with["commits"].as_array().unwrap();
    let entry = |sha: &str| commits.iter().find(|value| value["sha"] == sha).unwrap();
    assert_eq!(entry(&root)["parents"], json!([]));
    assert_eq!(entry(&root)["body"], "");
    assert_eq!(entry(&child)["parents"], json!([root]));
    assert_eq!(entry(&child)["subject"], "subject continued subject");
    assert_eq!(entry(&child)["body"], "line α\n最後\n\n");
    assert_eq!(entry(&merge)["parents"], json!([child, f.base]));
    assert_eq!(entry(&merge)["body"], "body\0with NUL\n\n");
    for commit in commits {
        let native = f.git_text(&[
            "show",
            "-s",
            "--no-show-signature",
            "--format=%an%x00%ae%x00%aI%x00%cI%x00%s",
            commit["sha"].as_str().unwrap(),
        ]);
        let fields: Vec<_> = native.trim_end_matches('\n').split('\0').collect();
        assert_eq!(fields.len(), 5, "native metadata oracle");
        for (name, expected) in [
            "author_name",
            "author_email",
            "authored_at",
            "committed_at",
            "subject",
        ]
        .into_iter()
        .zip(fields)
        {
            assert_eq!(commit[name], expected, "legacy {name}: {commit}");
        }
    }
    let omitted = f
        .call("git.log", json!({"repo":f.repo,"ref":merge,"limit":50}))
        .await;
    let explicit = f
        .call(
            "git.log",
            json!({"repo":f.repo,"ref":merge,"limit":50,"body":false}),
        )
        .await;
    assert_eq!(omitted, explicit);
    assert!(omitted.get("trust").is_none());
    let mut projected = with.clone();
    projected.as_object_mut().unwrap().remove("trust");
    for commit in projected["commits"].as_array_mut().unwrap() {
        commit.as_object_mut().unwrap().remove("body");
    }
    assert_eq!(
        omitted, projected,
        "only opt-in bodies change the old reply plus parents"
    );
    for bad in [json!(null), json!(0), json!("true"), json!([]), json!({})] {
        assert!(f
            .err("git.log", json!({"repo":f.repo,"body":bad}))
            .await
            .contains("invalid_params"));
    }
}

#[tokio::test]
#[serial_test::serial(git_dev_loop_env)]
async fn a35_body_separator_matches_native_git_without_cleaning_control_characters() {
    if crate::test_process::run_in_child() {
        return;
    }
    let f = Fixture::new(true, true).await;
    f.policy("git.log", "allow").await;
    for (message, expected) in [
        ("subject\n\n\u{c}\nbody\n", "\u{c}\nbody\n"),
        ("subject\n\u{c}\nbody\n", ""),
        ("subject\n\n\u{b}\nbody\n", "\u{b}\nbody\n"),
        ("subject\n\u{b}\nbody\n", ""),
        ("\n \t\r\nsubject\ncontinued\n \t\r\nbody\n\n", "body\n\n"),
    ] {
        let sha = a35_commit(&f, &[], message.as_bytes());
        let native = f.git_bytes(&["show", "-s", "--format=format:%b", &sha]);
        assert_eq!(
            native,
            expected.as_bytes(),
            "native body oracle: {message:?}"
        );
        let reply = f
            .call("git.log", json!({"repo":f.repo,"ref":sha,"body":true}))
            .await;
        assert_eq!(reply["commits"][0]["body"], expected);
        assert_eq!(reply["trust"], "untrusted");
    }
}

#[tokio::test]
#[serial_test::serial(git_dev_loop_env)]
async fn a35_is_ancestor_returns_captured_ids_without_repository_or_operation_receipt_writes() {
    if crate::test_process::run_in_child() {
        return;
    }
    let f = Fixture::new(true, true).await;
    f.policy("git.is_ancestor", "allow").await;
    let child = a35_commit(&f, &[&f.base], b"child\n");
    let unrelated = a35_commit(&f, &[], b"unrelated\n");
    let before_refs = f.git_bytes(&["show-ref"]);
    let before_objects = f.git_bytes(&["count-objects", "-v"]);
    let before_index = std::fs::read(f.repo.join(".git/index")).unwrap();
    let before_file = std::fs::read(f.repo.join("a.txt")).unwrap();
    let receipts = f.call("git.receipts", json!({"limit":500})).await;
    for (base, head, expected) in [
        (&f.base, &child, true),
        (&child, &f.base, false),
        (&unrelated, &child, false),
        (&child, &child, true),
    ] {
        let reply = f
            .call(
                "git.is_ancestor",
                json!({"repo":f.repo,"base":base,"head":head}),
            )
            .await;
        assert_eq!(
            reply,
            json!({"repo":f.repo,"gate":{"decision":"allow","source":"git_write.allowed","id":0},"base":base,"head":head,"is_ancestor":expected})
        );
    }
    let blob = f.git_text(&["rev-parse", "HEAD:a.txt"]);
    for missing in ["refs/heads/absent".to_owned(), blob.trim().to_owned()] {
        assert!(f
            .err(
                "git.is_ancestor",
                json!({"repo":f.repo,"base":missing,"head":child})
            )
            .await
            .contains("git_failed"));
    }
    for params in [
        json!({"repo":f.repo,"base":"","head":child}),
        json!({"repo":f.repo,"base":child,"head":null}),
        json!({"repo":f.repo,"base":child}),
        json!({"repo":f.repo,"base":child,"head":child,"extra":true}),
    ] {
        f.err("git.is_ancestor", params).await;
    }
    assert_eq!(f.git_bytes(&["show-ref"]), before_refs);
    assert_eq!(f.git_bytes(&["count-objects", "-v"]), before_objects);
    assert_eq!(
        std::fs::read(f.repo.join(".git/index")).unwrap(),
        before_index
    );
    assert_eq!(std::fs::read(f.repo.join("a.txt")).unwrap(), before_file);
    assert_eq!(f.call("git.receipts", json!({"limit":500})).await, receipts);
    assert!(
        !f.resolver_calls.exists(),
        "local reads never ask for a credential"
    );
    let help = f.registry.describe_verb("git.is_ancestor").unwrap();
    assert_eq!(help["input_schema"]["additionalProperties"], false);
    assert_eq!(
        help["input_schema"]["required"],
        json!(["repo", "base", "head"])
    );
}

#[tokio::test]
#[serial_test::serial(git_dev_loop_env)]
async fn a35_log_and_ancestry_use_resolved_ids_when_named_refs_move() {
    if crate::test_process::run_in_child() {
        return;
    }
    let f = Fixture::with_program("").await;
    f.policy("git.log", "allow").await;
    f.policy("git.is_ancestor", "allow").await;
    let child = a35_commit(&f, &[&f.base], b"child\n");
    let unrelated = a35_commit(&f, &[], b"unrelated\n");
    for (name, value) in [
        ("refs/heads/a35-log", &child),
        ("refs/heads/a35-base", &f.base),
        ("refs/heads/a35-head", &child),
    ] {
        output(
            command(&f.git, &f.repo, &["update-ref", name, value], true),
            None,
        );
    }
    a35_program(&f, &format!(
        "case \" $* \" in\n*' --log-size '*) {} -C {} update-ref refs/heads/a35-log {} || exit $? ;;\n*' merge-base --is-ancestor '*) {} -C {} update-ref refs/heads/a35-base {} || exit $? ;;\nesac",
        quoted(&f.git), quoted(&f.repo), unrelated, quoted(&f.git), quoted(&f.repo), unrelated,
    ));
    std::fs::write(f.dir.path().join("git-argv.log"), "").unwrap();
    let log = f
        .call(
            "git.log",
            json!({"repo":f.repo,"ref":"refs/heads/a35-log","limit":1}),
        )
        .await;
    assert_eq!(log["ref"], "refs/heads/a35-log");
    assert_eq!(log["commits"][0]["sha"], child);
    assert_eq!(
        f.git_text(&["rev-parse", "refs/heads/a35-log"]).trim(),
        unrelated
    );
    let ancestry = f
        .call(
            "git.is_ancestor",
            json!({"repo":f.repo,"base":"refs/heads/a35-base","head":"refs/heads/a35-head"}),
        )
        .await;
    assert_eq!(ancestry["base"], f.base);
    assert_eq!(ancestry["head"], child);
    assert_eq!(ancestry["is_ancestor"], true);
    let calls = f.program_argv();
    for name in ["a35-log", "a35-base", "a35-head"] {
        assert_eq!(
            calls
                .iter()
                .filter(|call| call.contains(" rev-parse ")
                    && call.contains(&format!("refs/heads/{name}^{{commit}}")))
                .count(),
            1
        );
    }
    let compare = calls
        .iter()
        .find(|call| call.contains(" merge-base --is-ancestor "))
        .unwrap();
    assert!(
        compare.ends_with(&format!("{} {child}", f.base)),
        "{compare}"
    );
}

#[tokio::test]
#[serial_test::serial(git_dev_loop_env)]
async fn a35_ancestry_policy_precedes_git_and_other_process_exits_refuse() {
    if crate::test_process::run_in_child() {
        return;
    }
    let f = Fixture::with_program("").await;
    f.policy("git.is_ancestor", "allow").await;
    let params = json!({"repo":f.repo,"base":f.base,"head":f.base});
    assert_eq!(
        f.call("git.is_ancestor", params.clone()).await["is_ancestor"],
        true
    );
    a35_program(
        &f,
        "case \" $* \" in *' merge-base --is-ancestor '*) exit 42 ;; esac",
    );
    let error = f.err("git.is_ancestor", params.clone()).await;
    assert!(
        error.contains("git_failed") && error.contains("exit status 42"),
        "{error}"
    );
    f.policy("git.is_ancestor", "deny").await;
    std::fs::write(f.dir.path().join("git-argv.log"), "").unwrap();
    assert!(f
        .err("git.is_ancestor", params)
        .await
        .contains("policy_denied"));
    assert!(
        f.program_argv().is_empty(),
        "denied ancestry must not resolve even one selector"
    );
    let outside = f.dir.path().join("outside");
    std::fs::create_dir(&outside).unwrap();
    assert!(f
        .err(
            "git.is_ancestor",
            json!({"repo":outside,"base":f.base,"head":f.base})
        )
        .await
        .contains("repo_not_allowlisted"));
    assert!(f.program_argv().is_empty());
}

#[tokio::test]
#[serial_test::serial(git_dev_loop_env)]
async fn a35_log_refuses_bad_framing_invalid_utf8_and_actual_output_overflow() {
    if crate::test_process::run_in_child() {
        return;
    }
    let f = Fixture::with_program("").await;
    f.policy("git.log", "allow").await;
    f.call("git.log", json!({"repo":f.repo,"body":true})).await;
    for (prelude, expected) in [
        ("case \" $* \" in *' --log-size '*) printf 'log size 2\\nx'; exit 0 ;; esac", "git_failed"),
        ("case \" $* \" in *' --log-size '*) printf 'log size 1\\n\\377\\000'; exit 0 ;; esac", "git_failed"),
        ("case \" $* \" in *' --log-size '*) dd if=/dev/zero bs=1048576 count=65 2>/dev/null; exit 0 ;; esac", "output_limit"),
    ] {
        a35_program(&f, prelude);
        assert!(f.err("git.log", json!({"repo":f.repo,"body":true})).await.contains(expected));
    }
    a35_program(&f, "");
    for (encoding, message, expected_subject) in [
        (
            None,
            b"subject\n\ninvalid \xff body\n".as_slice(),
            "subject",
        ),
        (
            Some("ISO-8859-1"),
            b"caf\xe9\n\nm\xe9moire\n".as_slice(),
            "café",
        ),
    ] {
        let sha = a35_encoded_commit(&f, &[&f.base], encoding, message);
        let native = f.git_text(&["show", "-s", "--format=format:%s", &sha]);
        assert_eq!(native, expected_subject, "native Git subject conversion");
        let omitted = f
            .call("git.log", json!({"repo":f.repo,"ref":sha,"limit":1}))
            .await;
        let explicit = f
            .call(
                "git.log",
                json!({"repo":f.repo,"ref":sha,"body":false,"limit":1}),
            )
            .await;
        assert_eq!(omitted, explicit);
        assert_eq!(omitted["commits"][0]["sha"], sha);
        assert_eq!(omitted["commits"][0]["subject"], native);
        assert_eq!(omitted["commits"][0]["parents"], json!([f.base]));
        assert!(omitted["commits"][0].get("body").is_none());
        assert!(omitted.get("trust").is_none());
        assert!(f
            .err(
                "git.log",
                json!({"repo":f.repo,"ref":sha,"body":true,"limit":1})
            )
            .await
            .contains("git_failed"));
    }
}
