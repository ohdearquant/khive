use super::*;
use khive_pack_blob::BlobPack;
use khive_pack_kg::KgPack;
use khive_pack_tool::ToolPack;
use khive_runtime::pack::PackRuntime;
use khive_runtime::{RuntimeConfig, VerbRegistry, VerbRegistryBuilder};
use khive_storage::types::PageRequest;
use khive_storage::types::{SqlStatement, SqlValue};
use khive_storage::EventFilter;
use khive_types::EventKind;
use khive_types::Namespace;
use std::path::PathBuf;

struct Fixture {
    runtime: KhiveRuntime,
    registry: VerbRegistry,
    token: NamespaceToken,
    _dir: tempfile::TempDir,
    root: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        Self::with_digest_timeout(None)
    }

    fn with_digest_timeout(binary_digest_timeout_s: Option<u64>) -> Self {
        Self::build(binary_digest_timeout_s, None)
    }

    /// A fixture whose runtime authorizes every token as `actor_id`, or as
    /// the anonymous actor when it is `None`.
    fn build(binary_digest_timeout_s: Option<u64>, actor_id: Option<&str>) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("exec-root");
        let runtime = KhiveRuntime::new(RuntimeConfig {
            db_path: None,
            actor_id: actor_id.map(str::to_string),
            exec: khive_runtime::engine_config::ExecSectionConfig {
                root: Some(root.to_string_lossy().into_owned()),
                binary_digest_timeout_s,
                ..Default::default()
            },
            ..RuntimeConfig::no_embeddings()
        })
        .unwrap();
        let token = runtime
            .authorize(Namespace::parse("local").unwrap())
            .unwrap();
        assert_eq!(token.actor().is_anonymous(), actor_id.is_none());
        let mut builder = VerbRegistryBuilder::new();
        builder.register(KgPack::new(runtime.clone()));
        builder.register(BlobPack::new(runtime.clone()));
        builder.register(ToolPack::new(runtime.clone()));
        builder.register(crate::ExecPack::new(runtime.clone()));
        let registry = builder.build().unwrap();
        registry.apply_schema_plans(runtime.backend());
        runtime.install_edge_rules(registry.all_edge_rules());
        Self {
            runtime,
            registry,
            token,
            _dir: dir,
            root,
        }
    }

    async fn call(&self, verb: &str, args: Value) -> Value {
        self.registry
            .dispatch(verb, args)
            .await
            .unwrap_or_else(|error| panic!("{verb}: {error}"))
    }

    /// exec.run as the caller `agent:pin`, the actor every run here names.
    async fn run_as_pin(&self, args: Value) -> Result<Value, String> {
        let identity = khive_runtime::RequestIdentity {
            namespace: "local".into(),
            actor_id: Some("agent:pin".into()),
            ..Default::default()
        };
        self.registry
            .dispatch_with_identity("exec.run", args, Some(identity))
            .await
            .map_err(|error| error.to_string())
    }

    async fn register_and_grant(&self) -> (khive_storage::Entity, Value) {
        self.call(
            "tool.register",
            json!({
                "name":"pin-shell", "kind":"tool", "source":"exec:/bin/sh",
                "side_effect":"write", "trust":"first_party",
                "schema":{"z":{"type":"string"}, "a":[{"y":2,"x":1},true,null]}
            }),
        )
        .await;
        let request = self
            .call(
                "tool.request",
                json!({"tool":"pin-shell", "actor":"agent:pin"}),
            )
            .await;
        let grant = self
            .call("tool.grant", json!({"id":request["request_id"]}))
            .await;
        let entity = khive_pack_tool::resolve_registered(&self.runtime, &self.token, "pin-shell")
            .await
            .unwrap();
        (entity, grant["grant"].clone())
    }

    async fn run_to_preflight_receipt(&self, expected_source: &str) -> Value {
        let error = self
            .run_as_pin(json!({
                "tool":"pin-shell", "actor":"agent:pin", "tree":"intentionally-invalid-tree"
            }))
            .await
            .unwrap_err();
        if expected_source == "grant" {
            assert!(
                error.contains("tree:"),
                "policy should allow before tree refusal: {error}"
            );
        } else {
            assert!(error.contains("= ask from default"), "{error}");
            assert!(
                !error.contains("tree:"),
                "pin mismatch must refuse before tree loading"
            );
        }
        let runs = self.call("exec.runs", json!({"actor":"agent:pin"})).await;
        let listed = &runs["runs"][0];
        let receipt = self.call("exec.receipt", json!({"id":listed["id"]})).await;
        assert_eq!(receipt["decision"]["source"], expected_source);
        assert!(!self.root.exists(), "preflight must not materialize a run");
        assert!(receipt.get("schema").is_none());
        assert!(receipt.get("definition_digest").is_none());
        assert!(receipt["decision"].get("definition_digest").is_none());
        receipt
    }

    async fn set_pin(&self, id: &Value, registry_id: Uuid, digest: &str) {
        let mut writer = self.runtime.sql().writer().await.unwrap();
        assert_eq!(writer.execute(SqlStatement {
            sql:"UPDATE tool_grants SET registry_id=?1, definition_digest=?2 WHERE namespace='local' AND id=?3".into(),
            params:vec![SqlValue::Text(registry_id.to_string()), SqlValue::Text(digest.into()), SqlValue::Text(id.as_str().unwrap().into())],
            label:Some("test_grant_pin_only_mutation".into()),
        }).await.unwrap(), 1);
    }
}

#[tokio::test]
async fn exec_preflight_writes_tool_check_decision_receipt() {
    let fixture = Fixture::new();
    let (entity, grant) = fixture.register_and_grant().await;
    let cursor = chrono::Utc::now().timestamp_micros().saturating_sub(1);
    fixture.run_to_preflight_receipt("grant").await;

    let page = fixture
        .runtime
        .list_events(
            &fixture.token,
            EventFilter {
                kinds: vec![EventKind::ToolCheckDecided],
                verbs: vec!["tool.check".into()],
                after: Some(cursor),
                ..EventFilter::default()
            },
            PageRequest {
                limit: 10,
                offset: 0,
            },
        )
        .await
        .expect("exec decision events");
    assert_eq!(page.items.len(), 1);
    let data = &page.items[0].payload;
    assert_eq!(data["actor"], "agent:pin");
    assert_eq!(data["tool"].as_str(), Some(entity.name.as_str()));
    assert_eq!(data["registered"], true);
    assert_eq!(data["decision"], "allow");
    assert_eq!(data["source"], "grant");
    assert_eq!(data["id"], grant["id"]);
    assert_eq!(data["scope"], Value::Null);
    assert_eq!(data["caller_verb"], "exec.run");
}

#[tokio::test]
async fn exec_preflight_matches_registry_name_folding() {
    for (stored_name, policy_name) in [("execshell", "ExecShell"), ("ExecShell", "execshell")] {
        let f = Fixture::new();
        f.call(
            "tool.register",
            json!({
                "name": stored_name, "source": "exec:/bin/sh",
                "side_effect": "read", "trust": "first_party"
            }),
        )
        .await;
        let policy = f
            .call(
                "tool.policy",
                json!({
                    "actor": "agent:fold", "tool": policy_name, "decision": "deny"
                }),
            )
            .await;
        let entity = khive_pack_tool::resolve_registered(&f.runtime, &f.token, policy_name)
            .await
            .unwrap();
        assert_eq!(entity.name, stored_name);
        let decision = preflight_policy(&f.runtime, &f.token, "agent:fold", &entity)
            .await
            .unwrap();
        assert_eq!(decision.decision, "deny");
        assert_eq!(decision.source, "policy");
        assert_eq!(
            decision.policy_id.as_deref(),
            policy["policy"]["id"].as_str()
        );
        let events = f
            .runtime
            .list_events(
                &f.token,
                EventFilter {
                    kinds: vec![EventKind::ToolCheckDecided],
                    ..EventFilter::default()
                },
                PageRequest {
                    limit: 10,
                    offset: 0,
                },
            )
            .await
            .unwrap();
        assert_eq!(events.items.len(), 1);
        let data = &events.items[0].payload;
        assert_eq!(data["tool"], stored_name);
        assert_eq!(data["actor"], "agent:fold");
        assert_eq!(data["caller_verb"], "exec.run");
        assert_eq!(data["registered"], true);
        assert_eq!(data["decision"], "deny");
        assert_eq!(data["source"], "policy");
        assert_eq!(data["id"], policy["policy"]["id"]);
        assert!(!f.root.exists());
    }
}

#[tokio::test]
async fn denied_tool_never_starts_binary_digest() {
    let f = Fixture::new();
    let binary = f._dir.path().join("digest-probe");
    std::fs::write(&binary, b"registered tool").unwrap();
    let canonical = std::fs::canonicalize(&binary).unwrap();
    let attempts = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    HASH_PROBE
        .lock()
        .unwrap()
        .push((canonical.clone(), attempts.clone()));
    f.call(
        "tool.register",
        json!({
            "name":"digest-probe", "kind":"tool",
            "source":format!("exec:{}", binary.display()),
            "side_effect":"write", "trust":"first_party"
        }),
    )
    .await;
    let error = f
        .run_as_pin(json!({"tool":"digest-probe", "actor":"agent:pin", "tree":"invalid-tree"}))
        .await
        .unwrap_err();
    let observed = attempts.load(std::sync::atomic::Ordering::SeqCst);
    HASH_PROBE
        .lock()
        .unwrap()
        .retain(|(target, _)| *target != canonical);
    assert!(error.contains("= ask from default"), "{error}");
    assert_eq!(observed, 0, "a denied tool triggered a binary digest read");
}

#[tokio::test]
async fn stalled_digest_refuses_at_deadline_without_publishing_a_digest() {
    let f = Fixture::with_digest_timeout(Some(1));
    let binary = f._dir.path().join("slow-digest-tool");
    std::fs::write(&binary, b"registered tool").unwrap();
    let canonical = std::fs::canonicalize(&binary).unwrap();
    let entered = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let release = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
    *DIGEST_STALL.lock().unwrap() = Some((canonical, Arc::clone(&entered), Arc::clone(&release)));

    f.call(
        "tool.register",
        json!({
            "name":"slow-digest-tool", "kind":"tool",
            "source":format!("exec:{}", binary.display()),
            "side_effect":"write", "trust":"first_party"
        }),
    )
    .await;
    let request = f
        .call(
            "tool.request",
            json!({"tool":"slow-digest-tool", "actor":"agent:pin"}),
        )
        .await;
    f.call("tool.grant", json!({"id":request["request_id"]}))
        .await;

    let outcome = tokio::time::timeout(
        Duration::from_secs(2),
        f.run_as_pin(
            json!({"tool":"slow-digest-tool", "actor":"agent:pin", "tree":"invalid-tree"}),
        ),
    )
    .await;
    {
        let (lock, signal) = &*release;
        *lock.lock().unwrap() = true;
        signal.notify_all();
    }
    *DIGEST_STALL.lock().unwrap() = None;
    let error = outcome
        .expect("the digest deadline did not bound the stalled reader")
        .unwrap_err();
    assert!(entered.load(Ordering::SeqCst), "the reader did not stall");
    assert!(error.to_string().contains("binary_digest_time_limit"));

    let runs = f.call("exec.runs", json!({"actor":"agent:pin"})).await;
    let receipt = f
        .call("exec.receipt", json!({"id":runs["runs"][0]["id"]}))
        .await;
    assert_eq!(receipt["refusal"]["code"], "binary_digest_time_limit");
    let detail = &receipt["refusal"]["detail"];
    assert_eq!(detail["time_cap_ms"], 1000);
    assert!(detail["elapsed_ms"].as_u64().unwrap() >= detail["time_cap_ms"].as_u64().unwrap());
    assert_eq!(detail["path_class"], "regular_file");
    assert!(receipt["sandbox"].is_null());
    assert!(!receipt.to_string().contains("tool_binary_digest"));
}

#[tokio::test]
async fn grant_and_exec_preflight_consume_identical_canonical_definition_bytes() {
    let f = Fixture::new();
    let (entity, grant) = f.register_and_grant().await;
    let receipt = f.run_to_preflight_receipt("grant").await;
    assert_eq!(receipt["decision"]["id"], grant["id"]);

    // Both helpers are used by the real consumers above, not by fixture setup.
    let granted = RegistryPin::from_entity(&entity).unwrap();
    let preflight = preflight_registry_pin(&entity).unwrap();
    assert_eq!(grant["registry_id"], entity.id.to_string());
    assert_eq!(grant["definition_digest"], granted.definition_digest());
    assert_eq!(granted.canonical_bytes(), preflight.canonical_bytes());
    assert_eq!(granted.canonical_bytes(), br#"{"schema":{"a":[{"x":1,"y":2},true,null],"z":{"type":"string"}},"side_effect":"write","source":"exec:/bin/sh","trust":"first_party"}"#);
    assert_eq!(granted.definition_digest(), preflight.definition_digest());

    // A structurally equal private pretty serializer disagrees as bytes.
    let private = serde_json::to_vec_pretty(&registry_policy_inputs(&entity)).unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&private).unwrap(),
        registry_policy_inputs(&entity)
    );
    assert_ne!(granted.canonical_bytes(), private.as_slice());
    let private_pin = RegistryPin::from_canonical_bytes(entity.id, private);
    assert_ne!(granted.definition_digest(), private_pin.definition_digest());
}

#[tokio::test]
async fn exec_preflight_rejects_wrong_pin_and_recovers_without_receipt_changes() {
    let f = Fixture::new();
    let (entity, grant) = f.register_and_grant().await;
    let pin = RegistryPin::from_entity(&entity).unwrap();
    f.run_to_preflight_receipt("grant").await;
    f.set_pin(&grant["id"], Uuid::new_v4(), pin.definition_digest())
        .await;
    f.run_to_preflight_receipt("default").await;
    f.set_pin(&grant["id"], entity.id, pin.definition_digest())
        .await;
    f.run_to_preflight_receipt("grant").await;
    f.set_pin(&grant["id"], entity.id, "different-digest").await;
    f.run_to_preflight_receipt("default").await;
    let rows = f
        .call(
            "tool.requests",
            json!({"status":"granted", "actor":"agent:pin"}),
        )
        .await;
    assert_eq!(rows["requests"][0]["status"], "granted");
}

#[tokio::test]
async fn exec_preflight_validates_the_snapshot_that_selected_its_binary() {
    let f = Fixture::new();
    let (selected, grant) = f.register_and_grant().await;
    let mut replacement = selected.clone();
    replacement.id = Uuid::new_v4();
    replacement.properties.as_mut().unwrap()["source"] = json!("exec:/bin/echo");
    let replacement_pin = RegistryPin::from_entity(&replacement).unwrap();
    f.set_pin(
        &grant["id"],
        replacement.id,
        replacement_pin.definition_digest(),
    )
    .await;

    let decision = preflight_policy(&f.runtime, &f.token, "agent:pin", &selected)
        .await
        .unwrap();
    assert_eq!(tool_binary(&selected).unwrap(), "/bin/sh");
    assert_eq!(decision.source, "default");
    let decision = preflight_policy(&f.runtime, &f.token, "agent:pin", &replacement)
        .await
        .unwrap();
    assert_eq!(tool_binary(&replacement).unwrap(), "/bin/echo");
    assert_eq!(decision.source, "grant");
}

#[tokio::test]
async fn visible_registration_legacy_grant_still_refuses_at_execution_preflight() {
    // Every token here is `agent:pin`, the actor the run names, so the run
    // passes the identity check and is decided by policy.
    let f = Fixture::build(None, Some("agent:pin"));
    let owner = f.runtime.authorize(Namespace::parse("b").unwrap()).unwrap();
    let caller = f
        .runtime
        .authorize_with_visibility(
            Namespace::parse("a").unwrap(),
            vec![Namespace::parse("b").unwrap()],
        )
        .unwrap();
    let registered = ToolPack::new(f.runtime.clone())
        .dispatch(
            "tool.register",
            json!({"name":"shared-shell", "source":"exec:/bin/sh", "side_effect":"write"}),
            &f.registry,
            &owner,
        )
        .await
        .unwrap();
    let id = registered["tool"]["full_id"].as_str().unwrap();
    f.runtime.sql().writer().await.unwrap().execute(SqlStatement {
        sql: "INSERT INTO tool_grants (id, namespace, actor, tool, status, requested_at) VALUES (?1, 'a', 'agent:pin', 'shared-shell', 'granted', 1)".into(),
        params: vec![SqlValue::Text(Uuid::new_v4().to_string())],
        label: Some("test_legacy_visible_grant".into()),
    }).await.unwrap();

    // The entity-based execution decision was already closed before name
    // resolution was fixed. Keep that independent enforcement control.
    let entity = f
        .runtime
        .get_entity(&owner, id.parse().unwrap())
        .await
        .unwrap();
    let control = preflight_policy(&f.runtime, &caller, "agent:pin", &entity)
        .await
        .unwrap();
    assert_eq!(control.decision, "ask");
    assert_eq!(control.source, "default");
    let pack = crate::ExecPack::new(f.runtime.clone());
    for reference in ["shared-shell", id] {
        let error = pack
            .dispatch(
                "exec.run",
                json!({"tool":reference, "actor":"agent:pin", "tree":"intentionally-invalid-tree"}),
                &f.registry,
                &caller,
            )
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("= ask from default"), "{error}");
        assert!(
            !error.contains("tree:"),
            "must refuse before tree loading: {error}"
        );
        let runs = pack
            .dispatch(
                "exec.runs",
                json!({"actor":"agent:pin"}),
                &f.registry,
                &caller,
            )
            .await
            .unwrap();
        let receipt = pack
            .dispatch(
                "exec.receipt",
                json!({"id":runs["runs"][0]["id"]}),
                &f.registry,
                &caller,
            )
            .await
            .unwrap();
        assert_eq!(receipt["decision"]["decision"], "ask");
        assert_eq!(receipt["decision"]["source"], "default");
        assert!(!f.root.exists(), "preflight must not materialize a run");
    }
}

#[tokio::test]
async fn a_declaration_written_under_an_active_grant_is_refused_until_granted_again() {
    // The BLAKE3 digest of the registered file, computed independently here.
    let digest = blake3::hash(&std::fs::read("/bin/sh").unwrap())
        .to_hex()
        .to_string();
    // Both keys in one storage write, as a networked row carries them, and
    // each key alone.
    let cases = [
        (
            "both",
            vec![
                ("network", json!("outbound")),
                ("executable_digest", json!(digest)),
            ],
        ),
        ("network", vec![("network", json!("outbound"))]),
        (
            "executable_digest",
            vec![("executable_digest", json!(digest))],
        ),
    ];
    for (key, writes) in cases {
        let f = Fixture::new();
        let (entity, grant) = f.register_and_grant().await;
        f.run_to_preflight_receipt("grant").await;
        let mut properties = entity.properties.clone().unwrap();
        for (name, value) in writes {
            properties[name] = value;
        }
        let mut writer = f.runtime.sql().writer().await.unwrap();
        assert_eq!(
            writer
                .execute(SqlStatement {
                    sql: "UPDATE entities SET version = version + 1, properties = ?1 WHERE id = ?2"
                        .into(),
                    params: vec![
                        SqlValue::Json(properties),
                        SqlValue::Text(entity.id.to_string()),
                    ],
                    label: Some("test_declaration_written_by_storage".into()),
                })
                .await
                .unwrap(),
            1
        );
        drop(writer);
        f.run_to_preflight_receipt("default").await;

        let request = f
            .call(
                "tool.request",
                json!({"tool":"pin-shell", "actor":"agent:pin"}),
            )
            .await;
        let regrant = f
            .call("tool.grant", json!({"id":request["request_id"]}))
            .await["grant"]
            .clone();
        assert_ne!(
            regrant["definition_digest"], grant["definition_digest"],
            "{key}"
        );
        let check = f
            .call(
                "tool.check",
                json!({"tool":"pin-shell", "actor":"agent:pin"}),
            )
            .await;
        assert_eq!(check["decision"], "allow", "{key}: {check}");
        assert_eq!(check["source"], "grant", "{key}: {check}");
        assert_eq!(check["grant_id"], regrant["id"], "{key}: {check}");
        if key == "executable_digest" {
            // A row without network reads no network condition at preflight.
            f.run_to_preflight_receipt("grant").await;
        }
    }
}
