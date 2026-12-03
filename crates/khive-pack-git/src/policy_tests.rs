use khive_pack_kg::KgPack;
use khive_pack_tool::ToolPack;
use khive_runtime::engine_config::{GitRepoAccess, GitWriteEntryConfig, GitWriteSectionConfig};
use khive_runtime::{KhiveRuntime, RuntimeConfig, VerbRegistryBuilder};
use khive_storage::types::{SqlStatement, SqlValue};
use serde_json::{json, Value};

use crate::local_handlers::policy_check_count;
use crate::receipts::{self, Disposition, Receipt};
use crate::GitPack;

#[tokio::test]
async fn arm26_gate_precedes_exactly_one_real_policy_decision() {
    for (gate_allows, policy_decision) in [(false, "allow"), (true, "deny"), (true, "allow")] {
        let directory = tempfile::tempdir().expect("repo directory");
        let repo = std::fs::canonicalize(directory.path()).expect("canonical directory");
        let actor = format!("policy-order:{}", uuid::Uuid::new_v4());
        let config = RuntimeConfig {
            db_path: None,
            git_write: GitWriteSectionConfig {
                allowed: if gate_allows {
                    vec![GitWriteEntryConfig {
                        repo: repo.display().to_string(),
                        branches: vec!["*".into()],
                        access: Default::default(),
                    }]
                } else {
                    vec![]
                },
                ..Default::default()
            },
            ..RuntimeConfig::no_embeddings()
        };
        let rt = KhiveRuntime::new(config).expect("runtime");
        let mut builder = VerbRegistryBuilder::new();
        builder.with_actor_id(Some(actor.clone()));
        builder.register(KgPack::new(rt.clone()));
        builder.register(ToolPack::new(rt.clone()));
        builder.register(GitPack::new(rt.clone()));
        builder.with_runtime_event_store(&rt).expect("audit store");
        let registry = builder.build().expect("registry");
        registry.apply_schema_plans(rt.backend());
        rt.install_edge_rules(registry.all_edge_rules());
        let policy = registry
            .dispatch(
                "tool.policy",
                json!({
                    "actor":actor,"tool":"git.reconcile","decision":policy_decision,
                }),
            )
            .await
            .expect("real policy row");
        let policy_id = policy["policy"]["id"].as_str().expect("stored policy id");

        // An unknown receipt without a prospective ref can be observed without
        // Git I/O, isolating the shared gate/policy seam from process behavior.
        let prior = Receipt::new(
            "local",
            &actor,
            "git.commit",
            repo.to_str().unwrap(),
            json!({}),
            json!({"decision":"allow","source":"git_write.allowed","id":0}),
            Value::Null,
        );
        receipts::insert(&rt, &prior)
            .await
            .expect("unknown prior intent");
        assert_eq!(policy_check_count(&actor), 0);
        let outcome = registry
            .dispatch("git.reconcile", json!({"receipt":prior.id}))
            .await;
        assert_eq!(policy_check_count(&actor), usize::from(gate_allows));
        let id = if gate_allows && policy_decision == "allow" {
            outcome.expect("policy allows read")["receipt_id"]
                .as_str()
                .expect("receipt id")
                .to_string()
        } else {
            let error = outcome.expect_err("refusal").to_string();
            error
                .split("receipt_id=")
                .nth(1)
                .expect("receipt id in refusal")
                .chars()
                .take_while(|c| c.is_ascii_hexdigit() || *c == '-')
                .collect()
        };
        let stored = receipts::load_owned(&rt, "local", &actor, &id)
            .await
            .expect("durable decision");
        if gate_allows {
            assert_eq!(
                stored.gate,
                json!({"decision":"allow","source":"git_write.allowed","id":0})
            );
            assert_eq!(
                stored.policy,
                json!({"decision":policy_decision,"source":"policy","id":policy_id})
            );
        } else {
            assert_eq!(stored.gate["decision"], "deny");
            assert!(stored.policy.is_null());
        }
        assert_eq!(
            policy_check_count(&actor),
            usize::from(gate_allows),
            "receipt reads must not add a policy decision"
        );
    }
}

/// A counted grant admits only a verb that spends its uses (ADR-180 Amendment 9 item 7), and
/// no git verb spends one, so an allow from a counted grant is refused before any git work and
/// the receipt's policy names the grant. An uncounted grant on the same verb admits (control).
#[tokio::test]
async fn a_counted_grant_does_not_admit_a_git_verb() {
    for uses in [Some(1), None] {
        let directory = tempfile::tempdir().expect("repo directory");
        let repo = std::fs::canonicalize(directory.path()).expect("canonical directory");
        let actor = format!("counted-grant:{}", uuid::Uuid::new_v4());
        let rt = KhiveRuntime::new(RuntimeConfig {
            db_path: None,
            git_write: GitWriteSectionConfig {
                allowed: vec![GitWriteEntryConfig {
                    repo: repo.display().to_string(),
                    branches: vec!["*".into()],
                    access: Default::default(),
                }],
                ..Default::default()
            },
            ..RuntimeConfig::no_embeddings()
        })
        .expect("runtime");
        let mut builder = VerbRegistryBuilder::new();
        builder.with_actor_id(Some(actor.clone()));
        builder.register(KgPack::new(rt.clone()));
        builder.register(ToolPack::new(rt.clone()));
        builder.register(GitPack::new(rt.clone()));
        builder.with_runtime_event_store(&rt).expect("audit store");
        let registry = builder.build().expect("registry");
        registry.apply_schema_plans(rt.backend());
        rt.install_edge_rules(registry.all_edge_rules());
        let requested = registry
            .dispatch(
                "tool.request",
                json!({"tool":"git.reconcile","actor":actor}),
            )
            .await
            .expect("grant request");
        let grant_id = requested["request_id"]
            .as_str()
            .expect("request id")
            .to_string();
        let mut grant = json!({"id":grant_id});
        if let Some(uses) = uses {
            grant["uses"] = json!(uses);
        }
        registry
            .dispatch_with_identity(
                "tool.grant",
                grant,
                Some(khive_runtime::RequestIdentity {
                    namespace: "local".into(),
                    actor_id: Some("owner:ops".into()),
                    ..Default::default()
                }),
            )
            .await
            .expect("grant decided by a second actor");

        let prior = Receipt::new(
            "local",
            &actor,
            "git.commit",
            repo.to_str().unwrap(),
            json!({}),
            json!({"decision":"allow","source":"git_write.allowed","id":0}),
            Value::Null,
        );
        receipts::insert(&rt, &prior)
            .await
            .expect("unknown prior intent");
        let outcome = registry
            .dispatch("git.reconcile", json!({"receipt":prior.id}))
            .await;
        let id = match uses {
            Some(_) => {
                let error = outcome.expect_err("a counted grant is refused").to_string();
                assert!(error.contains("policy_denied"), "{error}");
                error
                    .split("receipt_id=")
                    .nth(1)
                    .expect("receipt id in refusal")
                    .chars()
                    .take_while(|c| c.is_ascii_hexdigit() || *c == '-')
                    .collect::<String>()
            }
            None => outcome.expect("an uncounted grant admits")["receipt_id"]
                .as_str()
                .expect("receipt id")
                .to_string(),
        };
        let stored = receipts::load_owned(&rt, "local", &actor, &id)
            .await
            .expect("durable decision");
        let expected = match uses {
            Some(_) => json!({"decision":"deny","source":"counted_grant","id":grant_id}),
            None => json!({"decision":"allow","source":"grant","id":grant_id}),
        };
        assert_eq!(stored.policy, expected);

        // The refusal spends nothing: the grant still reports its one use.
        let checked = registry
            .dispatch("tool.check", json!({"tool":"git.reconcile"}))
            .await
            .expect("tool.check");
        assert_eq!(checked["grant_id"], json!(grant_id), "{checked}");
        assert_eq!(checked["uses_left"], json!(uses), "{checked}");
    }
}

/// A decision consults an active grant before any policy row, so a counted grant on a git verb
/// refuses that verb even where a policy row allows it. Revoking the grant (control) leaves the
/// policy row deciding, and the same call is admitted on it.
#[tokio::test]
async fn a_counted_grant_refuses_a_git_verb_a_policy_allows_until_it_is_revoked() {
    let directory = tempfile::tempdir().expect("repo directory");
    let repo = std::fs::canonicalize(directory.path()).expect("canonical directory");
    let actor = format!("counted-over-policy:{}", uuid::Uuid::new_v4());
    let rt = KhiveRuntime::new(RuntimeConfig {
        db_path: None,
        git_write: GitWriteSectionConfig {
            allowed: vec![GitWriteEntryConfig {
                repo: repo.display().to_string(),
                branches: vec!["*".into()],
                access: Default::default(),
            }],
            ..Default::default()
        },
        ..RuntimeConfig::no_embeddings()
    })
    .expect("runtime");
    let mut builder = VerbRegistryBuilder::new();
    builder.with_actor_id(Some(actor.clone()));
    builder.register(KgPack::new(rt.clone()));
    builder.register(ToolPack::new(rt.clone()));
    builder.register(GitPack::new(rt.clone()));
    builder.with_runtime_event_store(&rt).expect("audit store");
    let registry = builder.build().expect("registry");
    registry.apply_schema_plans(rt.backend());
    rt.install_edge_rules(registry.all_edge_rules());
    let owner = || {
        Some(khive_runtime::RequestIdentity {
            namespace: "local".into(),
            actor_id: Some("owner:ops".into()),
            ..Default::default()
        })
    };

    // The request is filed while nothing allows the verb; tool.request files none once a
    // policy allows it. The allow policy is written after the grant.
    let requested = registry
        .dispatch(
            "tool.request",
            json!({"tool":"git.reconcile","actor":actor}),
        )
        .await
        .expect("grant request");
    let grant_id = requested["request_id"]
        .as_str()
        .expect("request id")
        .to_string();
    registry
        .dispatch_with_identity("tool.grant", json!({"id":grant_id,"uses":1}), owner())
        .await
        .expect("grant decided by a second actor");
    let policy = registry
        .dispatch(
            "tool.policy",
            json!({"actor":actor,"tool":"git.reconcile","decision":"allow"}),
        )
        .await
        .expect("allow policy");
    let policy_id = policy["policy"]["id"]
        .as_str()
        .expect("stored policy id")
        .to_string();

    let reconcile = || async {
        let prior = Receipt::new(
            "local",
            &actor,
            "git.commit",
            repo.to_str().unwrap(),
            json!({}),
            json!({"decision":"allow","source":"git_write.allowed","id":0}),
            Value::Null,
        );
        receipts::insert(&rt, &prior)
            .await
            .expect("unknown prior intent");
        registry
            .dispatch("git.reconcile", json!({"receipt":prior.id}))
            .await
    };

    let error = reconcile()
        .await
        .expect_err("the counted grant decides over the policy")
        .to_string();
    assert!(error.contains("policy_denied"), "{error}");
    let id: String = error
        .split("receipt_id=")
        .nth(1)
        .expect("receipt id in refusal")
        .chars()
        .take_while(|c| c.is_ascii_hexdigit() || *c == '-')
        .collect();
    let stored = receipts::load_owned(&rt, "local", &actor, &id)
        .await
        .expect("durable decision");
    assert_eq!(
        stored.policy,
        json!({"decision":"deny","source":"counted_grant","id":grant_id})
    );

    registry
        .dispatch_with_identity("tool.revoke", json!({"id":grant_id}), owner())
        .await
        .expect("grant revoked by a second actor");
    let admitted = reconcile()
        .await
        .expect("the policy admits once the grant is revoked");
    let id = admitted["receipt_id"].as_str().expect("receipt id");
    let stored = receipts::load_owned(&rt, "local", &actor, id)
        .await
        .expect("durable decision");
    assert_eq!(
        stored.policy,
        json!({"decision":"allow","source":"policy","id":policy_id})
    );
}

/// ADR-108 Amendment 2: `git.gates` answers on a read entry and names its access, and a
/// write verb is refused at the allowlist with no policy decision. The same call on a write
/// entry (control) passes the allowlist and the policy and stops at the repository mapping,
/// which this fixture leaves out, so neither arm reaches git, a credential or the network.
#[tokio::test]
async fn a_read_entry_refuses_a_write_verb_before_any_policy_decision() {
    for access in [GitRepoAccess::Read, GitRepoAccess::Write] {
        let directory = tempfile::tempdir().expect("repo directory");
        std::fs::create_dir(directory.path().join(".git")).expect(".git entry");
        let repo = std::fs::canonicalize(directory.path()).expect("canonical directory");
        let actor = format!("read-entry:{}", uuid::Uuid::new_v4());
        let rt = KhiveRuntime::new(RuntimeConfig {
            db_path: None,
            git_write: GitWriteSectionConfig {
                allowed: vec![GitWriteEntryConfig {
                    repo: repo.display().to_string(),
                    branches: match access {
                        GitRepoAccess::Read => Vec::new(),
                        GitRepoAccess::Write => vec!["*".into()],
                    },
                    access,
                }],
                ..Default::default()
            },
            ..RuntimeConfig::no_embeddings()
        })
        .expect("runtime");
        let mut builder = VerbRegistryBuilder::new();
        builder.with_actor_id(Some(actor.clone()));
        builder.register(KgPack::new(rt.clone()));
        builder.register(ToolPack::new(rt.clone()));
        builder.register(GitPack::new(rt.clone()));
        builder.with_runtime_event_store(&rt).expect("audit store");
        let registry = builder.build().expect("registry");
        registry.apply_schema_plans(rt.backend());
        rt.install_edge_rules(registry.all_edge_rules());
        for tool in ["git.gates", "git.pr_close"] {
            registry
                .dispatch(
                    "tool.policy",
                    json!({"actor":actor,"tool":tool,"decision":"allow"}),
                )
                .await
                .expect("real policy row");
        }

        let gates = registry
            .dispatch("git.gates", json!({"repo":repo}))
            .await
            .expect("gates answers on either entry");
        assert_eq!(gates["gate"]["id"], json!(0));
        assert_eq!(gates["gates"][0]["access"], json!(access));

        let before = policy_check_count(&actor);
        let error = registry
            .dispatch(
                "git.pr_close",
                json!({"repo":repo,"number":1,"expected_head":"a".repeat(40)}),
            )
            .await
            .expect_err("no arm completes a close")
            .to_string();
        let id: String = error
            .split("receipt_id=")
            .nth(1)
            .expect("receipt id in refusal")
            .chars()
            .take_while(|c| c.is_ascii_hexdigit() || *c == '-')
            .collect();
        let receipt = receipts::load_owned(&rt, "local", &actor, &id)
            .await
            .expect("durable refusal");
        assert_eq!(receipt.disposition, Disposition::NotCommitted);
        match access {
            GitRepoAccess::Read => {
                assert!(error.contains("repo_read_only"), "{error}");
                assert_eq!(
                    receipt.gate,
                    json!({"decision":"deny","source":"git_write.allowed","id":"deny:repo_read_only"})
                );
                assert!(receipt.policy.is_null());
                assert_eq!(policy_check_count(&actor), before);
            }
            GitRepoAccess::Write => {
                assert!(!error.contains("repo_read_only"), "{error}");
                if cfg!(unix) {
                    assert!(error.contains("repository_unmapped"), "{error}");
                }
                assert_eq!(
                    receipt.gate,
                    json!({"decision":"allow","source":"git_write.allowed","id":0})
                );
                assert_eq!(policy_check_count(&actor), before + 1);
            }
        }
    }
}

#[tokio::test]
async fn reconcile_corrupt_owned_receipt_reports_storage_uncertainty_without_policy_or_rewrite() {
    async fn raw_row(rt: &KhiveRuntime, id: &str) -> Value {
        let mut reader = rt.sql().reader().await.expect("raw row reader");
        let rows = reader
            .query_all(SqlStatement {
                sql: "SELECT * FROM git_receipts WHERE id = ?1".into(),
                params: vec![SqlValue::Text(id.into())],
                label: Some("git_test_corrupt_receipt_snapshot".into()),
            })
            .await
            .expect("raw receipt snapshot");
        assert_eq!(rows.len(), 1);
        serde_json::to_value(rows).expect("serialize exact stored columns")
    }

    fn receipt_id(error: &str) -> String {
        error
            .split("receipt_id=")
            .nth(1)
            .expect("receipt id in error")
            .chars()
            .take_while(|c| c.is_ascii_hexdigit() || *c == '-')
            .collect()
    }

    let directory = tempfile::tempdir().expect("repo directory");
    let repo = std::fs::canonicalize(directory.path()).expect("canonical directory");
    let actor = format!("corrupt-receipt:{}", uuid::Uuid::new_v4());
    let rt = KhiveRuntime::new(RuntimeConfig {
        db_path: None,
        git_write: GitWriteSectionConfig {
            allowed: vec![GitWriteEntryConfig {
                repo: repo.display().to_string(),
                branches: vec!["*".into()],
                access: Default::default(),
            }],
            ..Default::default()
        },
        ..RuntimeConfig::no_embeddings()
    })
    .expect("runtime");
    let mut builder = VerbRegistryBuilder::new();
    builder.with_actor_id(Some(actor.clone()));
    builder.register(KgPack::new(rt.clone()));
    builder.register(ToolPack::new(rt.clone()));
    builder.register(GitPack::new(rt.clone()));
    builder.with_runtime_event_store(&rt).expect("audit store");
    let registry = builder.build().expect("registry");
    registry.apply_schema_plans(rt.backend());
    rt.install_edge_rules(registry.all_edge_rules());
    let prior = Receipt::new(
        "local",
        &actor,
        "git.commit",
        repo.to_str().unwrap(),
        json!({}),
        json!({"decision":"allow","source":"git_write.allowed","id":0}),
        Value::Null,
    );
    receipts::insert(&rt, &prior)
        .await
        .expect("owned prior intent");
    receipts::load_owned(&rt, "local", &actor, &prior.id)
        .await
        .expect("valid prior before corruption");
    let mut writer = rt.sql().writer().await.expect("corruption fixture writer");
    let changed = writer
        .execute(SqlStatement {
            // Valid JSON with an invalid receipt shape bypasses neither SQL constraints nor decoder.
            sql: "UPDATE git_receipts SET gate = '[]' WHERE id = ?1".into(),
            params: vec![SqlValue::Text(prior.id.clone())],
            label: Some("git_test_corrupt_owned_receipt".into()),
        })
        .await
        .expect("corrupt stored gate shape");
    assert_eq!(changed, 1);
    drop(writer);
    let original = raw_row(&rt, &prior.id).await;
    let error = registry
        .dispatch("git.reconcile", json!({"receipt":prior.id}))
        .await
        .expect_err("corrupt owned receipt cannot reconcile")
        .to_string();
    assert!(error.contains("receipt_storage"), "{error}");
    assert!(
        !error.contains("receipt_not_found"),
        "corruption must not be hidden as absence: {error}"
    );
    let failure = receipts::load_owned(&rt, "local", &actor, &receipt_id(&error))
        .await
        .expect("durable storage uncertainty");
    assert_eq!(failure.reason.as_deref(), Some("receipt_storage"));
    assert_eq!(failure.disposition, Disposition::Unknown);
    assert!(failure.policy.is_null());
    assert_eq!(policy_check_count(&actor), 0);
    assert_eq!(
        raw_row(&rt, &prior.id).await,
        original,
        "reconcile rewrote corrupt source evidence"
    );

    let foreign = Receipt::new(
        "local",
        "foreign-actor",
        "git.commit",
        repo.to_str().unwrap(),
        json!({}),
        json!({"decision":"allow","source":"git_write.allowed","id":0}),
        Value::Null,
    );
    receipts::insert(&rt, &foreign)
        .await
        .expect("foreign prior intent");
    for id in [uuid::Uuid::new_v4().to_string(), foreign.id] {
        let error = registry
            .dispatch("git.reconcile", json!({"receipt":id}))
            .await
            .expect_err("absent or foreign receipt")
            .to_string();
        assert!(error.contains("receipt_not_found"), "{error}");
        let refusal = receipts::load_owned(&rt, "local", &actor, &receipt_id(&error))
            .await
            .expect("durable not-found refusal");
        assert_eq!(refusal.reason.as_deref(), Some("receipt_not_found"));
        assert_eq!(refusal.disposition, Disposition::NotCommitted);
        assert!(refusal.policy.is_null());
    }
    assert_eq!(policy_check_count(&actor), 0);
    assert_eq!(raw_row(&rt, &prior.id).await, original);
}
