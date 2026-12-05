async fn assert_commit_git_tree(f: &Fixture, result: &Value) {
    let sha = result["sha"].as_str().expect("commit SHA");
    assert_eq!(
        result["git_tree"],
        f.git_text(&["rev-parse", &format!("{sha}^{{tree}}")])
    );
    f.success_receipt(result).await;
    let token = f.rt.authorize(khive_runtime::Namespace::local()).unwrap();
    let events =
        f.rt.events(&token)
            .unwrap()
            .query_events(
                khive_storage::event::EventFilter {
                    verbs: vec!["git.commit".into()],
                    ..Default::default()
                },
                khive_storage::types::PageRequest {
                    offset: 0,
                    limit: 100,
                },
            )
            .await
            .unwrap();
    let audit = events
        .items
        .iter()
        .find(|event| event.payload["sha"] == sha)
        .expect("supplementary commit audit");
    assert_eq!(audit.payload["git_tree"], result["git_tree"]);
}

#[tokio::test]
#[serial_test::serial(git_dev_loop_env)]
async fn a32_checkout_reuses_a_legacy_receipt_without_rewriting_it() {
    if crate::test_process::run_in_child() {
        return;
    }
    let f = Fixture::with_program(":").await;
    let first = f
        .call("git.checkout", json!({"repo":f.repo,"ref":f.base}))
        .await;
    let expected = f.git_text(&["rev-parse", &format!("{}^{{tree}}", f.base)]);
    assert_eq!(first["git_tree"], expected);
    f.success_receipt(&first).await;
    let mut old_result = first.clone();
    old_result.as_object_mut().unwrap().remove("git_tree");
    let mut writer = f.rt.sql().writer().await.unwrap();
    writer
        .execute(SqlStatement {
            sql: "UPDATE git_receipts SET result = ?1 WHERE id = ?2".into(),
            params: vec![
                SqlValue::Text(old_result.to_string()),
                SqlValue::Text(first["receipt_id"].as_str().unwrap().into()),
            ],
            label: Some("git_test_old_checkout_receipt".into()),
        })
        .await
        .unwrap();
    drop(writer);
    std::fs::write(f.dir.path().join("git-argv.log"), "").unwrap();
    let reused = f
        .call("git.checkout", json!({"repo":f.repo,"ref":f.base}))
        .await;
    assert_eq!(reused["commit"], first["commit"]);
    assert_eq!(reused["tree"], first["tree"]);
    assert_eq!(reused["git_tree"], expected);
    f.success_receipt(&reused).await;
    assert_eq!(
        f.receipt(first["receipt_id"].as_str().unwrap()).await["result"],
        old_result
    );
    assert!(
        f.program_argv()
            .iter()
            .all(|argv| !argv.contains("ls-tree") && !argv.contains("cat-file")),
        "the old receipt must actually be reused"
    );
}

#[tokio::test]
#[serial_test::serial(git_dev_loop_env)]
async fn a32_checkout_tree_follows_captured_commit_when_head_moves() {
    if crate::test_process::run_in_child() {
        return;
    }
    let native = quoted(&git_program());
    let f = Fixture::with_program(&format!(
        r#"
case "$*" in
  *"rev-parse --verify --end-of-options HEAD^{{commit}}")
    captured=$({native} "$@") || exit $?
    repo=
    previous=
    for arg do
      if [ "$previous" = -C ]; then repo="$arg"; break; fi
      previous="$arg"
    done
    rival=$(cat "$repo/race-next") || exit $?
    {native} -C "$repo" update-ref refs/heads/work "$rival" "$captured" || exit $?
    printf '%s\n' "$captured"
    exit 0;;
esac
"#
    ))
    .await;
    let expected = f.git_text(&["rev-parse", &format!("{}^{{tree}}", f.base)]);
    std::fs::write(f.repo.join("a.txt"), b"rival content\n").unwrap();
    f.git_bytes(&["add", "--", "a.txt"]);
    f.git_bytes(&["commit", "-q", "-m", "rival"]);
    let rival = f.git_text(&["rev-parse", "HEAD"]);
    let rival_tree = f.git_text(&["rev-parse", "HEAD^{tree}"]);
    assert_ne!(expected, rival_tree);
    f.git_bytes(&["update-ref", "refs/heads/work", &f.base]);
    std::fs::write(f.repo.join("race-next"), &rival).unwrap();
    let index = std::fs::read(f.repo.join(".git/index")).unwrap();
    let result = f
        .call("git.checkout", json!({"repo":f.repo,"ref":"HEAD"}))
        .await;
    assert_eq!(result["commit"], f.base);
    assert_eq!(result["git_tree"], expected);
    assert_eq!(f.git_text(&["rev-parse", "HEAD"]), rival);
    assert_eq!(std::fs::read(f.repo.join(".git/index")).unwrap(), index);
    assert_eq!(
        std::fs::read(f.repo.join("a.txt")).unwrap(),
        b"rival content\n"
    );
    f.success_receipt(&result).await;
}

#[tokio::test]
#[serial_test::serial(git_dev_loop_env)]
async fn a32_tree_identity_depends_on_contents_and_modes_not_commit_metadata() {
    if crate::test_process::run_in_child() {
        return;
    }
    let f = Fixture::new(true, true).await;
    f.policy("git.commit", "allow").await;
    let empty = f.tree(&[]).await;
    let first = f.call("git.commit", f.commit_params(&empty)).await;
    assert_commit_git_tree(&f, &first).await;
    let mut params = f.commit_params(&empty);
    params["expected_head"] = first["sha"].clone();
    params["message"] = json!("another message");
    let second = f.call("git.commit", params).await;
    assert_commit_git_tree(&f, &second).await;
    assert_ne!(first["sha"], second["sha"]);
    assert_eq!(first["git_tree"], second["git_tree"]);
    let empty_checkout = f
        .call("git.checkout", json!({"repo":f.repo,"ref":second["sha"]}))
        .await;
    assert_eq!(empty_checkout["tree"], empty);
    assert_eq!(empty_checkout["git_tree"], second["git_tree"]);
    f.success_receipt(&empty_checkout).await;
    let changed = f
        .tree(&[("run", b"#!/bin/sh\n", 755), ("link", b"run", 120000)])
        .await;
    let mut params = f.commit_params(&changed);
    params["expected_head"] = second["sha"].clone();
    let third = f.call("git.commit", params).await;
    assert_commit_git_tree(&f, &third).await;
    assert_ne!(third["git_tree"], second["git_tree"]);
    let third_sha = third["sha"].as_str().unwrap();
    let mut changed_author = command(
        &f.git,
        &f.repo,
        &[
            "commit-tree",
            third["git_tree"].as_str().unwrap(),
            "-p",
            third_sha,
            "-m",
            "same tree",
        ],
        true,
    );
    changed_author.env("GIT_AUTHOR_NAME", "Different Author");
    let same_tree_new_author = String::from_utf8(output(changed_author, None).stdout).unwrap();
    let checkout = f
        .call(
            "git.checkout",
            json!({"repo":f.repo,"ref":same_tree_new_author.trim()}),
        )
        .await;
    assert_eq!(checkout["git_tree"], third["git_tree"]);
    assert_eq!(checkout["tree"], changed);
    f.success_receipt(&checkout).await;
}
