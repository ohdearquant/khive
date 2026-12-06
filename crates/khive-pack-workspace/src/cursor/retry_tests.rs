#[tokio::test]
async fn mirror_unstable_files_keep_first_error_but_allow_later_files_and_retry_once() {
    const NAME: &str =
        "mirror_unstable_files_keep_first_error_but_allow_later_files_and_retry_once";
    if mirror_child(NAME) {
        return;
    }
    mirror_bounded(async {
        let tree = MirrorTree::new();
        let bad = [".khive/notes/a-changing.md", ".khive/notes/b-changing.md"];
        let good = ".khive/notes/c-healthy.md";
        for path in bad {
            tree.write(path, "original body");
        }
        let (runtime, registry, token) = mirror_fixture();
        let config = crate::WorkspaceMirrorConfig::from_defaults_for_test().unwrap();
        assert_eq!(crate::mirror::mirror_directory_once(&runtime, &registry, &token, &tree.0, &config).await.unwrap().committed, 2);
        let original_docs = mirror_documents(&runtime, &token).await;
        let (_, a_key) = mirror_slot(&tree, bad[0], &token);
        let (_, b_key) = mirror_slot(&tree, bad[1], &token);
        let cursors = [read(&runtime, &a_key).await, read(&runtime, &b_key).await];
        assert!(cursors.iter().all(Option::is_some));
        for path in bad {
            tree.write(path, "candidate body");
        }
        tree.write(good, "healthy body");
        let root = std::fs::canonicalize(&tree.0).unwrap();
        let bad_absolute = [root.join(bad[0]), root.join(bad[1])];
        let mut changed = Vec::new();
        let result = {
            let mut hook = |path: &std::path::Path| {
                if bad_absolute.iter().any(|bad| bad == path) {
                    let mut file = std::fs::OpenOptions::new().append(true).open(path).unwrap();
                    std::io::Write::write_all(&mut file, b" changed during read").unwrap();
                    changed.push(path.to_path_buf());
                }
            };
            crate::mirror::mirror_directory_once_with_read_hook(
                &runtime, &registry, &token, &tree.0, &config, &mut hook,
            ).await
        };
        assert_eq!(changed, bad_absolute);
        let error = result.expect_err("the pass must retain its first file failure");
        assert_eq!(error.file.as_deref(), Some(bad_absolute[0].as_path()));
        assert!(matches!(error.runtime_error(), Some(khive_runtime::RuntimeError::InvalidInput(message)) if message == "workspace mirror file changed while reading"));
        assert_eq!(error.commit_state, crate::mirror::FileCommitState::NotAttempted);
        assert_eq!(error.progress.committed, 1, "later healthy file must commit despite both earlier failures");
        assert_eq!([read(&runtime, &a_key).await, read(&runtime, &b_key).await], cursors);
        let docs = mirror_documents(&runtime, &token).await;
        assert_eq!(docs.len(), 3);
        assert!(original_docs.iter().all(|doc| docs.contains(doc)), "failed files must keep their original IDs and content");
        assert!(mirror_edges(&runtime, &token).await.is_empty());
        assert_eq!(mirror_lexical_rows(&runtime).await, (3, 3));
        let source: Vec<_> = bad.iter().chain(std::iter::once(&good)).map(|path| std::fs::read(root.join(path)).unwrap()).collect();
        assert_eq!(source[0], b"candidate body changed during read");
        assert_eq!(source[1], source[0]);
        assert_eq!(source[2], b"healthy body");

        let retry = crate::mirror::mirror_directory_once(&runtime, &registry, &token, &tree.0, &config).await.unwrap();
        assert_eq!((retry.committed, retry.unchanged), (2, 1));
        let docs = mirror_documents(&runtime, &token).await;
        assert_eq!(docs.len(), 5, "one new version per stable failed-file state");
        assert!(original_docs.iter().all(|doc| docs.contains(doc)));
        assert_eq!(mirror_edges(&runtime, &token).await.len(), 2);
        let after_retry = rows(&runtime).await;
        let noop = crate::mirror::mirror_directory_once(&runtime, &registry, &token, &tree.0, &config).await.unwrap();
        assert_eq!((noop.committed, noop.unchanged), (0, 3));
        assert_eq!(rows(&runtime).await, after_retry);
        assert_eq!(mirror_documents(&runtime, &token).await, docs);
        let after: Vec<_> = bad.iter().chain(std::iter::once(&good)).map(|path| std::fs::read(root.join(path)).unwrap()).collect();
        assert_eq!(after, source, "mirror passes must never write back to the source tree");
    }).await;
    mirror_done(NAME);
}

#[tokio::test]
async fn mirror_disappearing_selected_file_allows_later_file_and_stable_retry() {
    const NAME: &str = "mirror_disappearing_selected_file_allows_later_file_and_stable_retry";
    if mirror_child(NAME) {
        return;
    }
    mirror_bounded(async {
        let tree = MirrorTree::new();
        let missing = ".khive/notes/a-disappearing.md";
        let good = ".khive/notes/b-healthy.md";
        tree.write(missing, "retry body");
        tree.write(good, "healthy body");
        let (runtime, registry, token) = mirror_fixture();
        let config = crate::WorkspaceMirrorConfig::from_defaults_for_test().unwrap();
        let root = std::fs::canonicalize(&tree.0).unwrap();
        let missing_absolute = root.join(missing);
        let mut removed = false;
        let result = {
            let mut hook = |path: &std::path::Path| {
                if path == missing_absolute.as_path() {
                    std::fs::remove_file(path).unwrap();
                    removed = true;
                }
            };
            crate::mirror::mirror_directory_once_with_hook(
                &runtime, &registry, &token, &tree.0, &config, &mut hook,
            )
            .await
        };
        assert!(
            removed,
            "the selected regular file must disappear before opening"
        );
        // Non-Unix safe-open already classifies an unresolved entry as skipped.
        #[cfg(unix)]
        {
            let error = result.expect_err("retain the selected-file open error");
            assert_eq!(error.file.as_deref(), Some(missing_absolute.as_path()));
            assert_eq!(
                error.commit_state,
                crate::mirror::FileCommitState::NotAttempted
            );
            assert_eq!(error.progress.committed, 1);
            assert!(error.runtime_error().is_none());
        }
        #[cfg(not(unix))]
        assert_eq!(result.unwrap().committed, 1);
        let (_, key) = mirror_slot(&tree, missing, &token);
        assert_eq!(read(&runtime, &key).await, None);
        assert_eq!(mirror_documents(&runtime, &token).await.len(), 1);
        tree.write(missing, "retry body");
        let retry =
            crate::mirror::mirror_directory_once(&runtime, &registry, &token, &tree.0, &config)
                .await
                .unwrap();
        assert_eq!((retry.committed, retry.unchanged), (1, 1));
        assert!(read(&runtime, &key).await.is_some());
        assert_eq!(mirror_documents(&runtime, &token).await.len(), 2);
        assert!(mirror_edges(&runtime, &token).await.is_empty());
        assert_eq!(std::fs::read(root.join(good)).unwrap(), b"healthy body");
    })
    .await;
    mirror_done(NAME);
}

#[tokio::test]
async fn mirror_storage_failure_still_stops_before_a_later_healthy_file() {
    const NAME: &str = "mirror_storage_failure_still_stops_before_a_later_healthy_file";
    if mirror_child(NAME) {
        return;
    }
    mirror_bounded(async {
        let tree = MirrorTree::new();
        tree.write(".khive/notes/a-failed-write.md", "first file");
        tree.write(".khive/notes/b-healthy.md", "second file");
        let (runtime, registry, token) = mirror_fixture();
        let config = crate::WorkspaceMirrorConfig::from_defaults_for_test().unwrap();
        mirror_script(&runtime, "CREATE TRIGGER mirror_retry_fault BEFORE INSERT ON entities WHEN NEW.kind='document' AND NEW.name='.khive/notes/a-failed-write.md' BEGIN SELECT RAISE(ABORT, 'workspace-retry-storage-fault'); END;").await;
        let error = crate::mirror::mirror_directory_once(&runtime, &registry, &token, &tree.0, &config).await.unwrap_err();
        assert!(error.to_string().contains("workspace-retry-storage-fault"));
        assert_eq!(error.commit_state, crate::mirror::FileCommitState::Unconfirmed);
        assert_eq!(error.progress.committed, 0);
        assert!(mirror_documents(&runtime, &token).await.is_empty());
        assert!(rows(&runtime).await.is_empty());
        mirror_script(&runtime, "DROP TRIGGER mirror_retry_fault;").await;
        assert_eq!(crate::mirror::mirror_directory_once(&runtime, &registry, &token, &tree.0, &config).await.unwrap().committed, 2);
    }).await;
    mirror_done(NAME);
}
