// git.merge (ADR-182 Amendment 27).

/// Writes `files` as the whole top-level tree of a new commit on `parent`, touching neither
/// the working tree nor the index.
fn merge_commit_files(f: &Fixture, parent: &str, files: &[(&str, &[u8])], message: &str) -> String {
    let mut listing = String::new();
    for (path, bytes) in files {
        let blob = String::from_utf8(
            output(
                command(&f.git, &f.repo, &["hash-object", "-w", "--stdin"], true),
                Some(*bytes),
            )
            .stdout,
        )
        .expect("blob id");
        listing.push_str(&format!("100644 blob {}\t{path}\n", blob.trim()));
    }
    let tree = String::from_utf8(
        output(
            command(&f.git, &f.repo, &["mktree"], true),
            Some(listing.as_bytes()),
        )
        .stdout,
    )
    .expect("tree id");
    f.git_text(&["commit-tree", tree.trim(), "-p", parent, "-m", message])
}

fn merge_params(f: &Fixture, head: &str, base: &str) -> Value {
    json!({"repo":f.repo,"branch":"work","expected_head":head,"base":base,"message":"Merge main"})
}

/// Moves `work` to a branch commit and `origin/main` to a published base, both from the
/// fixture's first commit and touching different files.
fn merge_sides(f: &Fixture) -> (String, String) {
    let head = merge_commit_files(
        f,
        &f.base,
        &[("a.txt", b"ours\n"), ("removed.txt", b"delete me\n")],
        "branch side",
    );
    let base = merge_commit_files(
        f,
        &f.base,
        &[
            ("a.txt", b"old\n"),
            ("b.txt", b"theirs\n"),
            ("removed.txt", b"delete me\n"),
        ],
        "base side",
    );
    f.git_bytes(&["update-ref", "refs/heads/work", &head, &f.base]);
    f.git_bytes(&["update-ref", "refs/remotes/origin/main", &base]);
    (head, base)
}

/// The capability the native git lacks for `git.merge`, if any.
fn missing_merge_capability(f: &Fixture) -> Option<&'static str> {
    let help = command(&f.git, &f.repo, &["merge-tree", "-h"], true)
        .output()
        .expect("probe merge-tree");
    if !String::from_utf8_lossy(&help.stdout).contains("--write-tree") {
        return Some("merge-tree --write-tree");
    }
    let attr = command(
        &f.git,
        &f.repo,
        &[&format!("--attr-source={}", f.base), "version"],
        true,
    )
    .output()
    .expect("probe attr-source");
    (!attr.status.success()).then_some("--attr-source")
}

/// On a host whose git cannot merge here, the refusal is checked and the case ends.
async fn merge_unsupported_here(f: &Fixture, params: Value) -> bool {
    let Some(missing) = missing_merge_capability(f) else {
        return false;
    };
    let head = f.git_text(&["rev-parse", "refs/heads/work"]);
    let error = f.err("git.merge", params).await;
    assert!(error.contains("unsupported_toolchain"), "{error}");
    let receipt = f.refusal_receipt(&error).await;
    assert_eq!(
        receipt["result"]["toolchain"]["missing_capability"],
        missing
    );
    assert_eq!(f.git_text(&["rev-parse", "refs/heads/work"]), head);
    true
}

/// The conflict list a `merge_conflict` refusal carries after its receipt id.
fn refusal_conflicts(error: &str) -> Value {
    let start = error
        .find('{')
        .unwrap_or_else(|| panic!("no conflict list: {error}"));
    serde_json::Deserializer::from_str(&error[start..])
        .into_iter::<Value>()
        .next()
        .expect("conflict list")
        .expect("conflict list JSON")
}

#[tokio::test]
#[serial_test::serial(git_dev_loop_env)]
async fn arm140_clean_merge_records_both_parents_and_reconciles_by_marker() {
    if crate::test_process::run_in_child() {
        return;
    }

    let f = Fixture::new(true, true).await;
    f.policy("git.merge", "allow").await;
    let (head, base) = merge_sides(&f);
    if merge_unsupported_here(&f, merge_params(&f, &head, &base)).await {
        return;
    }
    let result = f.call("git.merge", merge_params(&f, &head, &base)).await;
    let sha = result["sha"].as_str().expect("merge commit").to_string();
    assert_eq!(
        f.git_text(&["rev-list", "--parents", "-n", "1", &sha]),
        format!("{sha} {head} {base}")
    );
    assert_eq!(result["parent"], head);
    assert_eq!(result["merge_parent"], base);
    assert_eq!(result["ref"], "refs/heads/work");
    assert_eq!(
        result["git_tree"],
        f.git_text(&["rev-parse", &format!("{sha}^{{tree}}")])
    );
    assert_eq!(f.git_text(&["rev-parse", "refs/heads/work"]), sha);
    assert_eq!(
        f.git_text(&["log", "-1", "--format=%s", &sha]),
        "Merge main"
    );
    assert_eq!(
        f.git_text(&["log", "-1", "--format=%an <%ae>", &sha]),
        "Mapped Author <mapped@example.invalid>"
    );

    // The tree a working-tree merge of the same two commits produces, in a scratch clone.
    let scratch = f.dir.path().join("scratch");
    let repo = f.repo.to_str().expect("repo path");
    output(
        command(
            &f.git,
            f.dir.path(),
            &["clone", "-q", repo, scratch.to_str().expect("scratch path")],
            true,
        ),
        None,
    );
    let steps: [&[&str]; 3] = [
        &[
            "fetch",
            "-q",
            repo,
            "+refs/remotes/origin/main:refs/heads/base-tip",
        ],
        &["checkout", "-q", "--detach", head.as_str()],
        &["merge", "-q", "--no-ff", "--no-edit", "base-tip"],
    ];
    for args in steps {
        output(command(&f.git, &scratch, args, true), None);
    }
    let native = String::from_utf8(
        output(
            command(&f.git, &scratch, &["rev-parse", "HEAD^{tree}"], true),
            None,
        )
        .stdout,
    )
    .expect("native tree");
    assert_eq!(result["git_tree"], native.trim());

    let receipt = f.success_receipt(&result).await;
    assert_eq!(receipt["inputs"]["base"], base);
    let receipt_id = result["receipt_id"].as_str().expect("receipt id");
    let mut writer = f.rt.sql().writer().await.expect("receipt writer");
    let changed = writer
        .execute(SqlStatement {
            sql: "UPDATE git_receipts SET disposition = 'unknown', finished_at = NULL WHERE id = ?1 AND namespace = 'local' AND actor = ?2".into(),
            params: vec![
                SqlValue::Text(receipt_id.into()),
                SqlValue::Text(ACTOR.into()),
            ],
            label: Some("git_merge_receipt_reconciliation".into()),
        })
        .await
        .expect("simulate an unsettled receipt");
    assert_eq!(changed, 1);
    drop(writer);
    let reconciled = f.call("git.reconcile", json!({"receipt":receipt_id})).await;
    assert_eq!(reconciled["receipt"]["disposition"], "committed");
}

#[tokio::test]
#[serial_test::serial(git_dev_loop_env)]
async fn arm140a_attributes_come_from_the_branch_and_repository_drivers_never_run() {
    if crate::test_process::run_in_child() {
        return;
    }

    let f = Fixture::new(true, true).await;
    f.policy("git.merge", "allow").await;
    let attributes: &[u8] = b"u.txt merge=union\nbin.dat binary\ncustom.txt merge=sentinel\n";
    let start = merge_commit_files(
        &f,
        &f.base,
        &[
            (".gitattributes", attributes),
            ("bin.dat", b"\0base\n"),
            ("custom.txt", b"base\n"),
            ("u.txt", b"one\n"),
        ],
        "attributes",
    );
    let side = |bin: &[u8], custom: &[u8], union: &[u8], message: &str| {
        merge_commit_files(
            &f,
            &start,
            &[
                (".gitattributes", attributes),
                ("bin.dat", bin),
                ("custom.txt", custom),
                ("u.txt", union),
            ],
            message,
        )
    };
    let head = side(b"\0ours\n", b"ours\n", b"one\nours\n", "ours");
    let base = side(b"\0theirs\n", b"theirs\n", b"one\ntheirs\n", "theirs");
    let union_only = side(b"\0base\n", b"base\n", b"one\ntheirs\n", "union only");
    f.git_bytes(&["update-ref", "refs/heads/work", &head, &f.base]);
    f.git_bytes(&["update-ref", "refs/remotes/origin/main", &base]);
    f.git_bytes(&["update-ref", "refs/remotes/origin/union", &union_only]);
    // A driver the repository defines would make custom.txt merge clean and leave a mark.
    let sentinel = f.dir.path().join("driver-ran");
    f.git_bytes(&[
        "config",
        "merge.sentinel.driver",
        &format!("printf ran > {}", quoted(&sentinel)),
    ]);
    if merge_unsupported_here(&f, merge_params(&f, &head, &base)).await {
        return;
    }

    let error = f.err("git.merge", merge_params(&f, &head, &base)).await;
    assert!(error.contains("merge_conflict"), "{error}");
    assert_eq!(
        refusal_conflicts(&error),
        json!({"count":2,"conflicts":[
            {"path":"bin.dat","type":"binary"},
            {"path":"custom.txt","type":"contents"},
        ]})
    );
    assert!(!sentinel.exists(), "a repository merge driver ran");
    assert_eq!(f.git_text(&["rev-parse", "refs/heads/work"]), head);

    // The union attribute, read from the branch's tree and absent from the working tree,
    // merges both sides' lines.
    let result = f
        .call("git.merge", merge_params(&f, &head, &union_only))
        .await;
    let sha = result["sha"].as_str().expect("merge commit");
    assert_eq!(
        f.git_bytes(&["cat-file", "blob", &format!("{sha}:u.txt")]),
        b"one\nours\ntheirs\n"
    );
    assert!(!sentinel.exists());
}

#[tokio::test]
#[serial_test::serial(git_dev_loop_env)]
async fn arm141_conflicts_refuse_with_every_path_and_its_type() {
    if crate::test_process::run_in_child() {
        return;
    }

    let f = Fixture::new(true, true).await;
    f.policy("git.merge", "allow").await;
    let head = merge_commit_files(
        &f,
        &f.base,
        &[("a.txt", b"ours\n"), ("c.txt", b"ours c\n")],
        "branch side",
    );
    let base = merge_commit_files(
        &f,
        &f.base,
        &[
            ("a.txt", b"theirs\n"),
            ("c.txt", b"theirs c\n"),
            ("removed.txt", b"edited\n"),
        ],
        "base side",
    );
    f.git_bytes(&["update-ref", "refs/heads/work", &head, &f.base]);
    f.git_bytes(&["update-ref", "refs/remotes/origin/main", &base]);
    if merge_unsupported_here(&f, merge_params(&f, &head, &base)).await {
        return;
    }
    let refs = f.git_bytes(&["show-ref"]);
    let error = f.err("git.merge", merge_params(&f, &head, &base)).await;
    assert!(error.contains("merge_conflict"), "{error}");
    assert_eq!(
        refusal_conflicts(&error),
        json!({"count":3,"conflicts":[
            {"path":"a.txt","type":"contents"},
            {"path":"c.txt","type":"add/add"},
            {"path":"removed.txt","type":"modify/delete"},
        ]})
    );
    let receipt = f.refusal_receipt(&error).await;
    assert_eq!(receipt["reason"], "merge_conflict");
    assert_eq!(receipt["result"]["conflict_count"], 3);
    assert!(
        !receipt.to_string().contains("removed.txt"),
        "the receipt keeps the count, not the paths"
    );
    assert_eq!(f.git_bytes(&["show-ref"]), refs);

    // More conflicted paths than any page the pack returns elsewhere: every one comes back.
    let many: Vec<(String, Vec<u8>, Vec<u8>)> = (0..600)
        .map(|i| {
            (
                format!("p{i:04}.txt"),
                format!("ours {i}\n").into_bytes(),
                format!("theirs {i}\n").into_bytes(),
            )
        })
        .collect();
    let ours: Vec<(&str, &[u8])> = many
        .iter()
        .map(|(p, o, _)| (p.as_str(), o.as_slice()))
        .collect();
    let theirs: Vec<(&str, &[u8])> = many
        .iter()
        .map(|(p, _, t)| (p.as_str(), t.as_slice()))
        .collect();
    let wide_head = merge_commit_files(&f, &head, &ours, "many ours");
    let wide_base = merge_commit_files(&f, &head, &theirs, "many theirs");
    f.git_bytes(&["update-ref", "refs/heads/work", &wide_head, &head]);
    f.git_bytes(&["update-ref", "refs/remotes/origin/wide", &wide_base]);
    let error = f
        .err("git.merge", merge_params(&f, &wide_head, &wide_base))
        .await;
    let listed = refusal_conflicts(&error);
    assert_eq!(listed["count"], 600);
    let conflicts = listed["conflicts"].as_array().expect("conflicts");
    assert_eq!(conflicts.len(), 600);
    assert_eq!(conflicts[599], json!({"path":"p0599.txt","type":"add/add"}));
}

#[tokio::test]
#[serial_test::serial(git_dev_loop_env)]
async fn arm142_only_a_published_base_not_yet_merged_is_accepted() {
    if crate::test_process::run_in_child() {
        return;
    }

    let f = Fixture::new(true, true).await;
    f.policy("git.merge", "allow").await;
    let (head, _) = merge_sides(&f);
    // Each commit carries the whole tree: the side keeps the start's files, so the control
    // merge below adds s.txt instead of deleting the a.txt the branch changed.
    let side = merge_commit_files(
        &f,
        &f.base,
        &[
            ("a.txt", b"old\n"),
            ("removed.txt", b"delete me\n"),
            ("s.txt", b"side\n"),
        ],
        "side",
    );
    let ahead = merge_commit_files(
        &f,
        &side,
        &[
            ("a.txt", b"old\n"),
            ("removed.txt", b"delete me\n"),
            ("s.txt", b"ahead\n"),
        ],
        "ahead",
    );
    f.git_bytes(&["update-ref", "refs/heads/side", &side]);
    f.git_bytes(&["update-ref", "refs/remotes/origin/ahead", &ahead]);
    f.git_bytes(&["update-ref", "refs/fetched/pull/7", &side]);
    let refs = f.git_bytes(&["show-ref"]);
    // A local branch tip, reachable from a remote-tracking tip, and a fetched pull head.
    let error = f.err("git.merge", merge_params(&f, &head, &side)).await;
    assert!(error.contains("merge_parent_unpublished"), "{error}");
    assert_eq!(
        f.refusal_receipt(&error).await["reason"],
        "merge_parent_unpublished"
    );
    assert_eq!(f.git_bytes(&["show-ref"]), refs);
    // Already in the branch's history, published or not.
    f.git_bytes(&["update-ref", "refs/remotes/origin/start", &f.base]);
    let error = f.err("git.merge", merge_params(&f, &head, &f.base)).await;
    assert!(error.contains("merge_parent_already_merged"), "{error}");
    assert_eq!(f.git_text(&["rev-parse", "refs/heads/work"]), head);
    assert_eq!(f.resolver_count(), 0);

    // Control: the same side commit merges once it is a remote-tracking tip.
    f.git_bytes(&["update-ref", "refs/remotes/origin/side", &side]);
    if merge_unsupported_here(&f, merge_params(&f, &head, &side)).await {
        return;
    }
    let result = f.call("git.merge", merge_params(&f, &head, &side)).await;
    assert_eq!(result["merge_parent"], side);
    let sha = result["sha"].as_str().expect("merge commit");
    assert_eq!(
        f.git_bytes(&["cat-file", "blob", &format!("{sha}:a.txt")]),
        b"ours\n"
    );
    assert_eq!(
        f.git_bytes(&["cat-file", "blob", &format!("{sha}:s.txt")]),
        b"side\n"
    );
}

#[tokio::test]
#[serial_test::serial(git_dev_loop_env)]
async fn arm143_an_ancestor_head_still_gets_a_two_parent_commit() {
    if crate::test_process::run_in_child() {
        return;
    }

    let f = Fixture::new(true, true).await;
    f.policy("git.merge", "allow").await;
    let base = merge_commit_files(
        &f,
        &f.base,
        &[("a.txt", b"new\n"), ("removed.txt", b"delete me\n")],
        "ahead of the branch",
    );
    f.git_bytes(&["update-ref", "refs/remotes/origin/main", &base]);
    if merge_unsupported_here(&f, merge_params(&f, &f.base, &base)).await {
        return;
    }
    let result = f.call("git.merge", merge_params(&f, &f.base, &base)).await;
    let sha = result["sha"].as_str().expect("merge commit");
    assert_ne!(sha, base, "the branch must not fast-forward");
    assert_eq!(
        f.git_text(&["rev-list", "--parents", "-n", "1", sha]),
        format!("{sha} {} {base}", f.base)
    );
    assert_eq!(
        f.git_text(&["rev-parse", &format!("{sha}^{{tree}}")]),
        f.git_text(&["rev-parse", &format!("{base}^{{tree}}")])
    );
}

#[tokio::test]
#[serial_test::serial(git_dev_loop_env)]
async fn arm144_a_stale_expected_head_refuses_before_merge_tree_runs() {
    if crate::test_process::run_in_child() {
        return;
    }

    let f = Fixture::with_program(":").await;
    f.policy("git.merge", "allow").await;
    let (head, base) = merge_sides(&f);
    let refs = f.git_bytes(&["show-ref"]);
    let error = f.err("git.merge", merge_params(&f, &f.base, &base)).await;
    assert!(error.contains("expected_head_mismatch"), "{error}");
    assert_eq!(f.git_bytes(&["show-ref"]), refs);
    let argv = f.program_argv();
    assert!(
        argv.iter().all(|line| !line.contains("merge-tree")),
        "{argv:?}"
    );
    assert_eq!(f.git_text(&["rev-parse", "refs/heads/work"]), head);

    // Control: the wrapper sees merge-tree once the expected head is current.
    if merge_unsupported_here(&f, merge_params(&f, &head, &base)).await {
        return;
    }
    f.call("git.merge", merge_params(&f, &head, &base)).await;
    assert!(f
        .program_argv()
        .iter()
        .any(|line| line.contains("merge-tree")));
}

#[tokio::test]
#[serial_test::serial(git_dev_loop_env)]
async fn arm145_a_deny_row_refuses_before_any_git_program_runs() {
    if crate::test_process::run_in_child() {
        return;
    }

    let f = Fixture::with_program(":").await;
    let (head, base) = merge_sides(&f);
    let deny = f.policy("git.merge", "deny").await;
    let error = f.err("git.merge", merge_params(&f, &head, &base)).await;
    assert!(error.contains("policy_denied"), "{error}");
    assert!(f.program_argv().is_empty(), "{:?}", f.program_argv());
    assert_eq!(f.git_text(&["rev-parse", "refs/heads/work"]), head);

    // Control: the same call merges once the row allows it. Lifting a deny names the row it
    // replaces.
    f.call(
        "tool.policy",
        json!({"actor": ACTOR, "tool": "git.merge", "decision": "allow", "replaces": deny}),
    )
    .await;
    if merge_unsupported_here(&f, merge_params(&f, &head, &base)).await {
        return;
    }
    let result = f.call("git.merge", merge_params(&f, &head, &base)).await;
    assert_eq!(result["parent"], head);
    assert!(f
        .program_argv()
        .iter()
        .any(|line| line.contains("merge-tree")));
}

#[tokio::test]
#[serial_test::serial(git_dev_loop_env)]
async fn arm146_a_program_without_write_tree_refuses_unsupported_toolchain() {
    if crate::test_process::run_in_child() {
        return;
    }

    let f = Fixture::with_program(
        "for arg do\n  if [ \"$arg\" = merge-tree ]; then\n    printf 'usage: git merge-tree [--trivial-merge] <base-tree> <branch1> <branch2>\\n'\n    exit 129\n  fi\ndone",
    )
    .await;
    f.policy("git.merge", "allow").await;
    let (head, base) = merge_sides(&f);
    let refs = f.git_bytes(&["show-ref"]);
    let error = f.err("git.merge", merge_params(&f, &head, &base)).await;
    assert!(error.contains("unsupported_toolchain"), "{error}");
    let receipt = f.refusal_receipt(&error).await;
    assert_eq!(
        receipt["result"]["toolchain"]["missing_capability"],
        "merge-tree --write-tree"
    );
    assert_eq!(f.git_bytes(&["show-ref"]), refs);
    assert_eq!(f.resolver_count(), 0);
}
