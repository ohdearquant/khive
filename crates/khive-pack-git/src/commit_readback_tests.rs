use super::*;
use std::os::unix::fs::PermissionsExt;

struct ReadbackFixture {
    repo: tempfile::TempDir,
    _remote: tempfile::TempDir,
    _shim: tempfile::TempDir,
    calls: std::path::PathBuf,
    before: String,
    registry: khive_runtime::VerbRegistry,
    pack: GitPack,
    token: NamespaceToken,
}

impl ReadbackFixture {
    async fn new(failure: &str) -> Self {
        let (repo, remote) = init_repo_with_remote();
        let before = head_sha(repo.path());
        let shim = tempfile::tempdir().unwrap();
        let calls = shim.path().join("calls");
        let program = shim.path().join("git-readback-wrapper");
        let native = Command::new("/usr/bin/which").arg("git").output().unwrap();
        assert!(native.status.success());
        let native = String::from_utf8(native.stdout).unwrap();
        let quote = |text: &str| format!("'{}'", text.replace('\'', "'\\''"));
        std::fs::write(
            &program,
            format!(
                r#"#!/bin/sh
operation=
selector=
for arg do
  case "$arg" in
    add|commit|rev-parse) operation="$arg" ;;
    HEAD) selector=head ;;
    *'^{{tree}}') selector=tree ;;
  esac
done
if [ -n "$operation" ]; then
  printf '%s:%s\n' "$operation" "$selector" >> {calls}
fi
case {failure}:"$operation":"$selector" in
  empty:rev-parse:head) exit 0 ;;
  malformed:rev-parse:head) printf 'not-a-commit\n'; exit 0 ;;
  head:rev-parse:head|tree:rev-parse:tree|add:add:|commit:commit:)
    printf 'injected fixture failure\n' >&2
    exit 128 ;;
esac
exec {native} "$@"
"#,
                calls = quote(calls.to_str().unwrap()),
                failure = quote(failure),
                native = quote(native.trim()),
            ),
        )
        .unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o700)).unwrap();
        let mut config = policy(repo.path(), &["main"]);
        config.program = Some(program);
        let (registry, pack, token) = registry_with_commit_decision(config, Some("allow")).await;
        std::fs::write(repo.path().join("a.txt"), b"unselected change").unwrap();
        std::fs::write(repo.path().join("b.txt"), b"selected change").unwrap();
        Self {
            repo,
            _remote: remote,
            _shim: shim,
            calls,
            before,
            registry,
            pack,
            token,
        }
    }

    async fn commit(&self) -> Result<Value, khive_runtime::RuntimeError> {
        self.registry
            .dispatch(
                "git.commit",
                json!({
                    "repo": self.repo.path(), "paths": ["b.txt"],
                    "message": "readback regression"
                }),
            )
            .await
    }

    fn git_text(&self, args: &[&str]) -> String {
        let output = git_command(self.repo.path()).args(args).output().unwrap();
        assert!(output.status.success(), "{args:?}: {output:?}");
        String::from_utf8(output.stdout).unwrap().trim().to_string()
    }

    fn calls(&self) -> Vec<String> {
        std::fs::read_to_string(&self.calls)
            .unwrap()
            .lines()
            .map(str::to_string)
            .collect()
    }

    fn assert_one_scoped_commit(&self) -> String {
        let after = head_sha(self.repo.path());
        assert_ne!(after, self.before);
        assert_eq!(self.git_text(&["rev-parse", "HEAD^"]), self.before);
        assert_eq!(self.git_text(&["rev-list", "--count", "HEAD"]), "2");
        assert_eq!(self.git_text(&["show", "HEAD:a.txt"]), "hello");
        assert_eq!(self.git_text(&["show", "HEAD:b.txt"]), "selected change");
        assert_eq!(
            std::fs::read(self.repo.path().join("a.txt")).unwrap(),
            b"unselected change"
        );
        assert_eq!(
            self.calls()
                .iter()
                .filter(|call| *call == "commit:")
                .count(),
            1
        );
        after
    }

    async fn assert_success_audit(&self, result: &Value) {
        let audits = write_audits(&self.pack, &self.token, "git.commit").await;
        assert_eq!(audits.len(), 1);
        let audit = &audits[0];
        assert_eq!(audit.outcome, EventOutcome::Success);
        assert_eq!(audit.payload["decision"], "allow");
        assert_eq!(audit.payload["branch"], "main");
        for field in ["repo", "sha", "git_tree", "disposition", "unavailable"] {
            assert_eq!(audit.payload.get(field), result.get(field), "{field}");
        }
    }
}

#[tokio::test]
async fn committed_paths_head_read_failure_returns_degraded_success_without_retry() {
    let _env_guard = crate::cache::ENV_MUTEX.lock().await;
    let fixture = ReadbackFixture::new("head").await;
    let result = fixture.commit().await.expect("commit already succeeded");
    fixture.assert_one_scoped_commit();
    assert_eq!(
        result,
        json!({
            "repo": std::fs::canonicalize(fixture.repo.path()).unwrap(),
            "disposition": "committed", "branch": "main",
            "unavailable": {"sha": "head_read_failed", "git_tree": "sha_unavailable"}
        })
    );
    assert_eq!(fixture.calls(), ["add:", "commit:", "rev-parse:head"]);
    fixture.assert_success_audit(&result).await;
}

#[tokio::test]
async fn committed_paths_invalid_head_output_is_not_reported_as_a_commit_id() {
    let _env_guard = crate::cache::ENV_MUTEX.lock().await;
    for failure in ["empty", "malformed"] {
        let fixture = ReadbackFixture::new(failure).await;
        let result = fixture.commit().await.expect("commit already succeeded");
        fixture.assert_one_scoped_commit();
        assert_eq!(
            result,
            json!({
                "repo": std::fs::canonicalize(fixture.repo.path()).unwrap(),
                "disposition": "committed", "branch": "main",
                "unavailable": {"sha": "head_read_failed", "git_tree": "sha_unavailable"}
            })
        );
        assert_eq!(fixture.calls(), ["add:", "commit:", "rev-parse:head"]);
        fixture.assert_success_audit(&result).await;
    }
}

#[tokio::test]
async fn committed_paths_tree_read_failure_retains_the_known_sha() {
    let _env_guard = crate::cache::ENV_MUTEX.lock().await;
    let fixture = ReadbackFixture::new("tree").await;
    let result = fixture.commit().await.expect("commit already succeeded");
    let sha = fixture.assert_one_scoped_commit();
    assert_eq!(
        result,
        json!({
            "repo": std::fs::canonicalize(fixture.repo.path()).unwrap(), "sha": sha,
            "disposition": "committed", "unavailable": {"git_tree": "tree_read_failed"}
        })
    );
    assert_eq!(
        fixture.calls(),
        ["add:", "commit:", "rev-parse:head", "rev-parse:tree"]
    );
    fixture.assert_success_audit(&result).await;
}

#[tokio::test]
async fn committed_paths_verified_success_keeps_the_original_shape_and_scope() {
    let _env_guard = crate::cache::ENV_MUTEX.lock().await;
    let fixture = ReadbackFixture::new("none").await;
    let result = fixture.commit().await.expect("verified commit");
    let sha = fixture.assert_one_scoped_commit();
    let expected = json!({
        "repo": std::fs::canonicalize(fixture.repo.path()).unwrap(), "sha": sha,
        "git_tree": fixture.git_text(&["rev-parse", "HEAD^{tree}"])
    });
    assert_eq!(result, expected);
    assert_eq!(
        serde_json::to_vec(&result).unwrap(),
        serde_json::to_vec(&expected).unwrap()
    );
    fixture.assert_success_audit(&result).await;
}

#[tokio::test]
async fn paths_stage_and_commit_failures_keep_error_audits_and_do_not_read_back() {
    let _env_guard = crate::cache::ENV_MUTEX.lock().await;
    for failure in ["add", "commit"] {
        let fixture = ReadbackFixture::new(failure).await;
        let error = fixture.commit().await.expect_err("write did not succeed");
        assert!(error.to_string().contains("injected fixture failure"));
        assert_eq!(head_sha(fixture.repo.path()), fixture.before);
        assert_eq!(fixture.git_text(&["rev-list", "--count", "HEAD"]), "1");
        let expected = if failure == "add" {
            vec!["add:"]
        } else {
            vec!["add:", "commit:"]
        };
        assert_eq!(fixture.calls(), expected);
        let audits = write_audits(&fixture.pack, &fixture.token, "git.commit").await;
        assert_eq!(audits.len(), 1);
        assert_eq!(audits[0].outcome, EventOutcome::Error);
        assert_eq!(audits[0].payload["decision"], "allow");
        assert!(audits[0].payload.get("disposition").is_none());
        assert!(audits[0].payload.get("sha").is_none());
    }
}
