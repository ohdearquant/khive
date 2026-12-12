use super::*;
use khive_runtime::{BlobConfig, Namespace, StorageSectionConfig};

#[test]
fn pack_backend_config_uses_main_or_explicit_assignment() {
    let mut config: KhiveConfig = toml::from_str(
        "[[backends]]\nname = 'main'\npath = 'main.db'\n\
             [[backends]]\nname = 'other'\npath = 'other.db'\n\
             [packs.kg]\nbackend = 'other'\nno_embed = true\n",
    )
    .unwrap();
    let (backend, no_embed) = resolve_pack_backend_config(&config, "kg").unwrap();
    assert_eq!(backend.name, "other");
    assert!(no_embed);
    config.packs.clear();
    let (backend, no_embed) = resolve_pack_backend_config(&config, "kg").unwrap();
    assert_eq!(backend.name, "main");
    assert!(!no_embed);
}

#[test]
fn pack_backend_config_refuses_missing_and_duplicate_routes() {
    let mut config: KhiveConfig = toml::from_str(
        "[[backends]]\nname = 'main'\npath = 'main.db'\n\
             [packs.kg]\nbackend = 'missing'\n",
    )
    .unwrap();
    let error = resolve_pack_backend_config(&config, "kg")
        .unwrap_err()
        .to_string();
    assert!(error.starts_with("absent backend route:"), "{error}");
    assert!(error.contains("defined backends: main"), "{error}");
    config.packs.clear();
    config.backends.push(config.backends[0].clone());
    let error = resolve_pack_backend_config(&config, "kg")
        .unwrap_err()
        .to_string();
    assert!(error.starts_with("ambiguous backend route:"), "{error}");
    assert!(error.contains("duplicate backend names"), "{error}");
    config.backends.clear();
    assert!(resolve_pack_backend_config(&config, "kg")
        .unwrap_err()
        .to_string()
        .starts_with("absent backend route:"));
}

#[tokio::test(flavor = "current_thread")]
async fn schema_prepare_waits_for_gc_owner_off_the_async_worker() {
    let dir = tempfile::tempdir().expect("temp dir");
    let database = dir.path().join("owner-wait.db");
    let backend = Arc::new(StorageBackend::sqlite_for_test(&database).expect("open backend"));
    let owner = khive_db::stores::blob::acquire_database_gc_owner(backend.sql().as_ref())
        .await
        .expect("pre-hold database GC owner");
    let released = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let released_by_task = Arc::clone(&released);

    tokio::spawn(async move {
        tokio::task::yield_now().await;
        released_by_task.store(true, std::sync::atomic::Ordering::SeqCst);
        drop(owner);
    });

    let version = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        prepare_core_schema_for_boot(Arc::clone(&backend), "owner wait regression"),
    )
    .await
    .expect("current-thread runtime must keep scheduling while schema preparation waits")
    .expect("schema preparation after owner release");

    assert_eq!(
        version,
        khive_db::MIGRATIONS
            .last()
            .expect("migration ledger")
            .version
    );
    assert!(
        released.load(std::sync::atomic::Ordering::SeqCst),
        "the owner-release task must run before schema preparation can complete"
    );
}

#[cfg(unix)]
use khive_storage::test_support::freeze_snapshot_sidecars;
use serial_test::serial;
use std::io::Write;

// #689: `config_discovery_db_anchor` is a pure function (no env/cwd
// dependency), so its explicit-vs-unset contract is covered here without
// the env-mutation isolation the cwd/HOME-dependent tests below require.
#[test]
fn config_discovery_db_anchor_unset_is_none() {
    assert_eq!(
        config_discovery_db_anchor(None),
        None,
        "unset --db must not anchor discovery on the materialized home default"
    );
}

#[test]
fn config_discovery_db_anchor_explicit_matches_resolve_db_anchor() {
    assert_eq!(
        config_discovery_db_anchor(Some("/tmp/explicit.db")),
        khive_runtime::resolve_db_anchor(Some("/tmp/explicit.db")),
        "an explicit --db must anchor discovery identically to resolve_db_anchor"
    );
}

#[test]
fn config_discovery_db_anchor_memory_sentinel_is_none() {
    assert_eq!(config_discovery_db_anchor(Some(":memory:")), None);
}

// #1586: the resolved-database disclosure must name the concrete resolved
// path (or the ephemeral in-memory marker) so a default-targeted write is
// visible at startup.
#[test]
fn resolved_database_disclosure_names_file_path() {
    let line =
        resolved_database_disclosure(Some(std::path::Path::new("/home/op/.khive/khive.db")), &[]);
    assert!(
        line.contains("/home/op/.khive/khive.db"),
        "disclosure must carry the resolved path; got: {line}"
    );
    assert!(
        line.starts_with("database:"),
        "disclosure is a single labelled startup line; got: {line}"
    );
}

#[test]
fn resolved_database_disclosure_marks_memory_ephemeral() {
    let line = resolved_database_disclosure(None, &[]);
    assert!(
        line.contains(":memory:") && line.contains("ephemeral"),
        "in-memory disclosure must say the target is ephemeral; got: {line}"
    );
}

#[test]
fn wal_ceiling_disclosure_names_disabled_default_and_read_only_policy() {
    let config = RuntimeConfig {
        db_path: Some(std::path::PathBuf::from("/tmp/khive-wal-disclosure.db")),
        ..RuntimeConfig::default()
    };
    assert_eq!(
            resolved_wal_ceiling_disclosure(&config, &[], false),
            "wal_ceiling: main: configured_bytes=0 effective_bytes=0 source=default enabled=false status=disabled"
        );

    let backend = BackendConfig {
        name: "archive".into(),
        kind: BackendKind::Sqlite,
        path: Some(std::path::PathBuf::from("/tmp/khive-wal-archive.db")),
        cache_mb: None,
        journal_mode: None,
        wal_ceiling_bytes: Some(8192),
        disk_reserve_bytes: None,
        disk_guard_deadline_ms: None,
        served_kinds: None,
        read_only: true,
    };
    assert_eq!(
            resolved_wal_ceiling_disclosure(&config, &[backend], false),
            "wal_ceiling: archive: configured_bytes=8192 effective_bytes=0 source=backend_field enabled=false status=read_only_not_enforced"
        );
}

#[test]
fn wal_ceiling_disclosure_escapes_log_unsafe_characters_in_backend_names() {
    let config = RuntimeConfig {
        db_path: Some(std::path::PathBuf::from("/tmp/khive-wal-disclosure.db")),
        ..RuntimeConfig::default()
    };
    let disclose = |name: &str| {
        let backend = BackendConfig {
            name: name.into(),
            kind: BackendKind::Sqlite,
            path: Some(std::path::PathBuf::from("/tmp/khive-wal-archive.db")),
            cache_mb: None,
            journal_mode: None,
            wal_ceiling_bytes: None,
            disk_reserve_bytes: None,
            disk_guard_deadline_ms: None,
            served_kinds: None,
            read_only: false,
        };
        resolved_wal_ceiling_disclosure(&config, &[backend], false)
    };

    // One arm per category: Cc newline and ESC, Cf bidi override, Zl, Zp.
    for (raw, escaped) in [
        ('\n', "\\u{000a}"),
        ('\u{1b}', "\\u{001b}"),
        ('\u{202e}', "\\u{202e}"),
        ('\u{2028}', "\\u{2028}"),
        ('\u{2029}', "\\u{2029}"),
    ] {
        let line = disclose(&format!("arch{raw}ive"));
        assert!(
            !line.contains(raw),
            "U+{:04X} must not reach the startup line raw; got {line:?}",
            raw as u32
        );
        assert!(
            line.starts_with(&format!(
                "wal_ceiling: arch{escaped}ive: configured_bytes=0"
            )),
            "U+{:04X} is escaped and the rest of the name is kept; got {line:?}",
            raw as u32
        );
    }

    // Accented and CJK names are ordinary text and print unchanged.
    assert!(
        disclose("archivé字").starts_with("wal_ceiling: archivé字: configured_bytes=0"),
        "non-ASCII letters must be kept"
    );
}

#[test]
fn wal_ceiling_disclosure_masks_credentials_in_backend_names() {
    let config = RuntimeConfig {
        db_path: Some(std::path::PathBuf::from("/tmp/khive-wal-disclosure.db")),
        ..RuntimeConfig::default()
    };
    let disclose = |name: &str| {
        let backend = BackendConfig {
            name: name.into(),
            kind: BackendKind::Sqlite,
            path: Some(std::path::PathBuf::from("/tmp/khive-wal-archive.db")),
            cache_mb: None,
            journal_mode: None,
            wal_ceiling_bytes: None,
            disk_reserve_bytes: None,
            disk_guard_deadline_ms: None,
            served_kinds: None,
            read_only: false,
        };
        resolved_wal_ceiling_disclosure(&config, &[backend], false)
    };

    // A credential pasted into a backend name is masked like any other log text.
    let password = "S3cr3tP4ss";
    let line = disclose(&format!(
        "{}://dbuser:{password}@db.example.com:5432/archive",
        "postgresql"
    ));
    assert!(
        !line.contains(password),
        "a credential in a backend name must not reach the startup line; got {line:?}"
    );
}

#[test]
fn named_backend_ceiling_identity_agrees_with_the_opener_resolution() {
    // The named-backend opener resolves from the backend field and the
    // environment snapshot only, never from `wal_ceiling_bytes`. The
    // fingerprint must therefore also encode a disabled ceiling here.
    let dir = tempfile::tempdir().expect("named backend ceiling tempdir");
    let config = RuntimeConfig {
        db_path: Some(dir.path().join("main.db")),
        packs: vec!["kg".to_string()],
        wal_ceiling_bytes: 1 << 20,
        wal_ceiling_configured_bytes: 0,
        wal_ceiling_env_raw: None,
        ..RuntimeConfig::no_embeddings()
    };
    let backend = |name: &str| BackendConfig {
        name: name.into(),
        kind: BackendKind::Sqlite,
        path: Some(dir.path().join(format!("{name}.db"))),
        cache_mb: None,
        journal_mode: None,
        wal_ceiling_bytes: None,
        disk_reserve_bytes: None,
        disk_guard_deadline_ms: None,
        served_kinds: None,
        read_only: false,
    };
    let topology = KhiveConfig {
        backends: vec![backend("archive"), backend("main")],
        ..KhiveConfig::default()
    };

    for declared in &topology.backends {
        let policy = wal_ceiling_policy_for_backend(&config, declared)
            .expect("resolve named backend ceiling");
        assert_eq!(
            policy.bytes, 0,
            "the opener enables no ceiling for backend {}",
            declared.name
        );
    }
    let config_id = crate::server::compute_config_id(&config, Some(&topology));
    let topology_part = &config_id[config_id.find(";backends=[").expect("topology present")..];
    assert_eq!(
        topology_part.matches(":wal_ceiling_bytes=0").count(),
        topology.backends.len(),
        "the fingerprint must agree with the opener for named backends; got {topology_part}"
    );
    assert_eq!(
        topology_part.matches("wal_ceiling_bytes=").count(),
        topology.backends.len(),
        "no named backend may encode a ceiling its opener does not enable; got {topology_part}"
    );
}

#[test]
fn single_backend_opener_uses_effective_ceiling_when_configured_value_is_zero() {
    // An enabled ceiling that this build cannot yet enforce refuses to
    // open, so a refusal naming the ceiling proves the opener applied it;
    // a silently dropped ceiling would open successfully.
    const CEILING: u64 = 1 << 20;
    let dir = tempfile::tempdir().expect("single backend ceiling tempdir");
    let mut config = RuntimeConfig {
        db_path: Some(dir.path().join("single.db")),
        wal_ceiling_bytes: CEILING,
        wal_ceiling_configured_bytes: 0,
        ..RuntimeConfig::no_embeddings()
    };

    let host_error = open_single_backend(&mut config, Some(2))
        .err()
        .expect("the host opener must not drop an enabled effective ceiling");
    assert!(
        matches!(
            host_error.downcast_ref::<khive_db::SqliteError>(),
            Some(khive_db::SqliteError::WalCapacityUnavailable { bytes, .. })
                if *bytes == CEILING
        ),
        "host opener refusal must name the effective ceiling; got {host_error:#}"
    );

    let runtime_dir = tempfile::tempdir().expect("runtime ceiling tempdir");
    let runtime_error = KhiveRuntime::new(RuntimeConfig {
        db_path: Some(runtime_dir.path().join("runtime.db")),
        ..config.clone()
    })
    .err()
    .expect("the runtime constructor must not drop an enabled effective ceiling");
    assert!(
        matches!(
            &runtime_error,
            khive_runtime::RuntimeError::Storage(khive_storage::StorageError::Driver { source, .. })
                if matches!(source.downcast_ref(), Some(khive_db::SqliteError::WalCapacityUnavailable { bytes, .. }) if *bytes == CEILING)
        ),
        "runtime refusal must name the same ceiling; got {runtime_error:?}"
    );

    // A disabled ceiling still opens on the same path.
    let mut disabled = RuntimeConfig {
        db_path: Some(dir.path().join("disabled.db")),
        wal_ceiling_bytes: 0,
        wal_ceiling_configured_bytes: 0,
        ..config
    };
    open_single_backend(&mut disabled, Some(2)).expect("a disabled ceiling opens");
}

#[test]
fn resolved_actor_disclosure_names_attributed_actor() {
    let line = resolved_actor_disclosure(Some("lambda:worker"));
    assert_eq!(line, "actor: \"lambda:worker\" (resolved; attributed)");
}

#[test]
fn resolved_actor_disclosure_marks_local_unattributed() {
    let line = resolved_actor_disclosure(None);
    assert_eq!(
        line,
        "actor: \"local\" (resolved; unattributed local fallback)"
    );
}

// Multi-backend mode: writes go to the config-declared backend paths, not
// the resolved anchor path — the disclosure must name the real targets and
// must NOT present the anchor as the write target.
#[test]
fn resolved_database_disclosure_names_backend_targets_in_multi_backend_mode() {
    let backends = vec![
        BackendConfig {
            name: "main".into(),
            kind: BackendKind::Sqlite,
            path: Some(std::path::PathBuf::from("/data/main.db")),
            cache_mb: None,
            journal_mode: None,
            wal_ceiling_bytes: None,
            disk_reserve_bytes: None,
            disk_guard_deadline_ms: None,
            served_kinds: None,
            read_only: false,
        },
        BackendConfig {
            name: "scratch".into(),
            kind: BackendKind::Memory,
            // Stray path on a memory backend: ignored by construction, so
            // the disclosure must not present it as a write target.
            path: Some(std::path::PathBuf::from("/data/ignored-stray.db")),
            cache_mb: None,
            journal_mode: None,
            wal_ceiling_bytes: None,
            disk_reserve_bytes: None,
            disk_guard_deadline_ms: None,
            served_kinds: None,
            read_only: false,
        },
    ];
    let anchor = std::path::Path::new("/home/op/.khive/khive.db");
    let line = resolved_database_disclosure(Some(anchor), &backends);
    assert!(
        line.contains("main=/data/main.db") && line.contains("scratch=:memory:"),
        "multi-backend disclosure must name each declared target; got: {line}"
    );
    assert!(
        !line.contains("/home/op/.khive/khive.db"),
        "multi-backend disclosure must not present the anchor path as a write target; got: {line}"
    );
    assert!(
            !line.contains("ignored-stray"),
            "a memory backend's stray configured path is ignored by construction and must not be disclosed; got: {line}"
        );
}

// A `:memory:` override with declared backends forces every backend
// ephemeral (force_memory), so the ephemeral line wins over the backend
// listing.
#[test]
fn resolved_database_disclosure_memory_override_wins_over_backends() {
    let backends = vec![BackendConfig {
        name: "main".into(),
        kind: BackendKind::Sqlite,
        path: Some(std::path::PathBuf::from("/data/main.db")),
        cache_mb: None,
        journal_mode: None,
        wal_ceiling_bytes: None,
        disk_reserve_bytes: None,
        disk_guard_deadline_ms: None,
        served_kinds: None,
        read_only: false,
    }];
    let line = resolved_database_disclosure(None, &backends);
    assert!(
            line.contains("ephemeral") && !line.contains("/data/main.db"),
            "memory-forced run must disclose ephemerality, not the overridden file targets; got: {line}"
        );
}

fn write_config(dir: &std::path::Path, body: &str) -> PathBuf {
    let path = dir.join("khive.toml");
    let mut f = std::fs::File::create(&path).expect("create config file");
    f.write_all(body.as_bytes()).expect("write config");
    path
}

fn kg_test_packs() -> Vec<String> {
    vec!["kg".to_string()]
}

fn resolve_packs(
    config: &std::path::Path,
    cli_packs: Option<Vec<String>>,
    no_embed: bool,
) -> Vec<String> {
    resolve_runtime_config(RuntimeConfigInputs {
        db: Some(":memory:"),
        config: Some(config),
        namespace: Namespace::parse("local").expect("ns"),
        namespace_explicit: false,
        actor_explicit: false,
        no_embed,
        packs: cli_packs,
        brain_profile: None,
    })
    .expect("resolve config")
    .packs
}

/// ADR-170 host-class contract: the shared resolver must emit the events
/// split in DIRECT mode (socket-less), because most of its callers —
/// one-shot CLI hosts and every test that builds a server — have no
/// events daemon to forward to. A resolver that emits a socket here
/// routes those hosts' events at a daemon that does not exist: appends
/// are silently dropped and synchronous provenance reads fail closed
/// (measured: the schedule drain refused to dispatch a due event).
/// Resident daemon hosts get forwarding only through the explicit
/// upgrade, at a socket derived beside the events db (never a global
/// socket, which would cross-wire a second database's events).
#[test]
#[serial]
fn resolver_emits_direct_events_mode_and_daemon_upgrade_derives_socket_beside_db() {
    let _env = ClearedKhiveEnvGuard::clear();
    let dir = tempfile::tempdir().expect("temp dir");
    let db = dir.path().join("khive.db");
    let mut resolved = resolve_runtime_config(RuntimeConfigInputs {
        db: Some(db.to_str().expect("utf8")),
        config: None,
        namespace: Namespace::parse("local").expect("ns"),
        namespace_explicit: false,
        actor_explicit: false,
        no_embed: true,
        packs: Some(kg_test_packs()),
        brain_profile: None,
    })
    .expect("resolve config");

    let split = resolved
        .events_split
        .as_ref()
        .expect("file-backed resolution must configure the events split");
    // The sidecar derives from the full main-db file name with the
    // parent canonicalized (macOS temp dirs live behind /var symlinks).
    let dir_real = dir.path().canonicalize().expect("canonicalize temp dir");
    assert_eq!(split.db_path, dir_real.join("khive.db.events.db"));
    assert_eq!(
        split.socket_path, None,
        "the shared resolver must emit direct mode; only daemon hosts upgrade"
    );

    enable_events_forwarding_for_daemon(&mut resolved);
    let split = resolved.events_split.as_ref().expect("split still set");
    assert_eq!(
        split.socket_path.as_deref(),
        Some(dir_real.join("khive.db.events.sock").as_path()),
        "daemon upgrade must derive the socket beside the events db, not globally"
    );

    // In-memory resolutions carry no event-plane split at all.
    let in_memory = resolve_runtime_config(RuntimeConfigInputs {
        db: Some(":memory:"),
        config: None,
        namespace: Namespace::parse("local").expect("ns"),
        namespace_explicit: false,
        actor_explicit: false,
        no_embed: true,
        packs: Some(kg_test_packs()),
        brain_profile: None,
    })
    .expect("resolve in-memory config");
    assert!(in_memory.events_split.is_none());
}

#[test]
#[serial]
fn config_pack_selection_applies_to_both_embedding_paths() {
    let _env = ClearedKhiveEnvGuard::clear();
    let dir = tempfile::tempdir().expect("temp dir");
    let path = write_config(dir.path(), "[runtime]\npacks = [\"kg\", \"gtd\"]\n");

    assert_eq!(resolve_packs(&path, None, false), vec!["kg", "gtd"]);
    assert_eq!(resolve_packs(&path, None, true), vec!["kg", "gtd"]);
}

#[test]
#[serial]
fn env_pack_selection_overrides_config_file() {
    let _env = ClearedKhiveEnvGuard::clear();
    std::env::set_var("KHIVE_PACKS", "kg, gtd");
    let dir = tempfile::tempdir().expect("temp dir");
    let path = write_config(dir.path(), "[runtime]\npacks = [\"kg\", \"memory\"]\n");

    assert_eq!(resolve_packs(&path, None, true), vec!["kg", "gtd"]);
}

#[test]
#[serial]
fn cli_pack_selection_overrides_env_and_config_file() {
    let _env = ClearedKhiveEnvGuard::clear();
    std::env::set_var("KHIVE_PACKS", "kg,gtd");
    let dir = tempfile::tempdir().expect("temp dir");
    let path = write_config(dir.path(), "[runtime]\npacks = [\"kg\", \"memory\"]\n");

    assert_eq!(
        resolve_packs(&path, Some(vec!["kg".to_string()]), true),
        vec!["kg"]
    );
}

#[test]
#[serial]
fn empty_cli_and_env_pack_layers_fall_through_to_config() {
    let _env = ClearedKhiveEnvGuard::clear();
    std::env::set_var("KHIVE_PACKS", " ,  ");
    let dir = tempfile::tempdir().expect("temp dir");
    let path = write_config(dir.path(), "[runtime]\npacks = [\"kg\", \"memory\"]\n");

    assert_eq!(
        resolve_packs(&path, Some(Vec::new()), true),
        vec!["kg", "memory"]
    );
}

#[test]
#[serial]
fn empty_config_pack_selection_uses_linked_packs() {
    let _env = ClearedKhiveEnvGuard::clear();
    let dir = tempfile::tempdir().expect("temp dir");
    let path = write_config(dir.path(), "[runtime]\npacks = []\n");

    let linked = RuntimeConfig::built_in_packs();
    assert!(linked.iter().any(|name| name == "kg"));
    let mut expected: Vec<String> = khive_runtime::PackRegistry::discovered_names()
        .into_iter()
        .filter(|name| *name != "telemetry")
        .map(str::to_owned)
        .collect();
    expected.sort_unstable();
    assert_eq!(linked, expected);
    assert_eq!(resolve_packs(&path, None, true), linked);
}

#[test]
#[serial]
fn backend_assignment_table_does_not_select_packs() {
    let _env = ClearedKhiveEnvGuard::clear();
    let dir = tempfile::tempdir().expect("temp dir");
    let path = write_config(
        dir.path(),
        "[runtime]\npacks = [\"kg\"]\n\n[packs.gtd]\nbackend = \"main\"\n",
    );

    assert_eq!(resolve_packs(&path, None, true), vec!["kg"]);
}

// The resolver MUST honor config-file `[[engines]]` over RuntimeConfig
// defaults — otherwise `kkernel reindex` embeds for the wrong model set
// versus what `kkernel mcp` serves recall from. Regression for PR #8
// blocker.
#[test]
#[serial]
fn resolver_uses_config_file_engines_over_defaults() {
    // Ensure a stale ambient value cannot leak into either branch.
    std::env::remove_var("KHIVE_EMBEDDING_MODEL");
    // The shipped default is single-engine, so leaving the additional list
    // unset would make "the config file overrode the default" and "there
    // was nothing to override" produce the same empty result, and the
    // final assertion below would stop discriminating. Declare one
    // deliberately so the override remains observable.
    std::env::set_var("KHIVE_ADDITIONAL_EMBEDDING_MODELS", "paraphrase");

    let default_cfg = RuntimeConfig::default();
    let default_primary = format!("{:?}", default_cfg.embedding_model);
    assert!(
            !default_cfg.additional_embedding_models.is_empty(),
            "precondition: default config must carry an additional engine for this test to discriminate"
        );

    let dir = tempfile::tempdir().expect("temp dir");
    // A single non-default engine that differs from the default primary.
    let path = write_config(
        dir.path(),
        r#"
[[engines]]
name = "primary"
model = "bge-small-en-v1.5"
default = true
"#,
    );

    let resolved = resolve_runtime_config(RuntimeConfigInputs {
        db: Some(":memory:"),
        config: Some(&path),
        namespace: Namespace::parse("local").expect("ns"),
        namespace_explicit: false,
        actor_explicit: false,
        no_embed: false,
        packs: Some(kg_test_packs()),
        brain_profile: None,
    })
    .expect("resolve config");

    let resolved_primary = format!("{:?}", resolved.embedding_model);
    assert_ne!(
        resolved_primary, default_primary,
        "resolved primary engine must come from the config file, not the default"
    );
    assert!(
        resolved.embedding_model.is_some(),
        "config-file engine must resolve to a primary embedding model"
    );
    assert!(
        resolved.additional_embedding_models.is_empty(),
        "config file declares one engine; additional list must be empty (not the default's)"
    );
    assert_eq!(resolved.db_path, None, ":memory: must map to in-memory db");

    std::env::remove_var("KHIVE_ADDITIONAL_EMBEDDING_MODELS");
}

/// Regression for #379: when the loaded config file has NO `[[engines]]`
/// block, `KHIVE_EMBEDDING_MODEL` is genuinely used as the fallback — it
/// must resolve into `RuntimeConfig::embedding_model`, not be discarded.
/// The startup warning must not fire in this case either (the env pair is
/// applied, not overridden) — see the `resolve_config` fix.
#[test]
#[serial]
fn resolver_falls_back_to_env_when_config_has_no_engines() {
    std::env::remove_var("KHIVE_ADDITIONAL_EMBEDDING_MODELS");
    std::env::set_var("KHIVE_EMBEDDING_MODEL", "bge-small-en-v1.5");

    let dir = tempfile::tempdir().expect("temp dir");
    // Config file present, but with no [[engines]] block at all.
    let path = write_config(
        dir.path(),
        r#"
[runtime]
brain_profile = "unrelated"
"#,
    );

    let resolved = resolve_runtime_config(RuntimeConfigInputs {
        db: Some(":memory:"),
        config: Some(&path),
        namespace: Namespace::parse("local").expect("ns"),
        namespace_explicit: false,
        actor_explicit: false,
        no_embed: false,
        packs: Some(kg_test_packs()),
        brain_profile: None,
    })
    .expect("resolve config");

    std::env::remove_var("KHIVE_EMBEDDING_MODEL");

    assert_eq!(
        format!("{:?}", resolved.embedding_model),
        "Some(BgeSmallEnV15)",
        "KHIVE_EMBEDDING_MODEL must be applied as the fallback when the \
             config file has no [[engines]] block, not treated as ignored"
    );
}

/// Regression for PR #52: project-toml brain_profile
/// MUST win over KHIVE_BRAIN_PROFILE env var.
///
/// Merged ADR-035 §Precedence: CLI > project toml > global toml > env > default.
/// Before the fix, the env var was bound into the clap `brain_profile` arg and
/// placed at tier-1 via RuntimeConfig::default() in the base_config spread,
/// causing env to override TOML.
#[test]
#[serial]
fn brain_profile_config_beats_env() {
    std::env::set_var("KHIVE_BRAIN_PROFILE", "env-profile");

    let dir = tempfile::tempdir().expect("temp dir");
    let path = write_config(
        dir.path(),
        r#"
[runtime]
brain_profile = "project-profile"
"#,
    );

    let resolved = resolve_runtime_config(RuntimeConfigInputs {
        db: Some(":memory:"),
        config: Some(&path),
        namespace: Namespace::parse("local").expect("ns"),
        namespace_explicit: false,
        actor_explicit: false,
        no_embed: false,
        packs: Some(kg_test_packs()),
        brain_profile: None, // no explicit CLI flag
    })
    .expect("resolve config");

    std::env::remove_var("KHIVE_BRAIN_PROFILE");

    assert_eq!(
        resolved.brain_profile.as_deref(),
        Some("project-profile"),
        "project TOML brain_profile must win over KHIVE_BRAIN_PROFILE env var"
    );
}

/// Env var is used when no CLI flag and no TOML value are present.
#[test]
#[serial]
fn brain_profile_env_fallback_when_no_toml() {
    std::env::set_var("KHIVE_BRAIN_PROFILE", "env-profile");

    let dir = tempfile::tempdir().expect("temp dir");
    // Config file without [runtime] brain_profile.
    let path = write_config(
        dir.path(),
        r#"
[[engines]]
name = "primary"
model = "bge-small-en-v1.5"
default = true
"#,
    );

    let resolved = resolve_runtime_config(RuntimeConfigInputs {
        db: Some(":memory:"),
        config: Some(&path),
        namespace: Namespace::parse("local").expect("ns"),
        namespace_explicit: false,
        actor_explicit: false,
        no_embed: false,
        packs: Some(kg_test_packs()),
        brain_profile: None,
    })
    .expect("resolve config");

    std::env::remove_var("KHIVE_BRAIN_PROFILE");

    assert_eq!(
        resolved.brain_profile.as_deref(),
        Some("env-profile"),
        "env var must be used when no CLI flag and no TOML brain_profile is set"
    );
}

/// CLI flag wins over both TOML and env var.
#[test]
#[serial]
fn brain_profile_cli_wins_over_all() {
    std::env::set_var("KHIVE_BRAIN_PROFILE", "env-profile");

    let dir = tempfile::tempdir().expect("temp dir");
    let path = write_config(
        dir.path(),
        r#"
[runtime]
brain_profile = "project-profile"
"#,
    );

    let resolved = resolve_runtime_config(RuntimeConfigInputs {
        db: Some(":memory:"),
        config: Some(&path),
        namespace: Namespace::parse("local").expect("ns"),
        namespace_explicit: false,
        actor_explicit: false,
        no_embed: false,
        packs: Some(kg_test_packs()),
        brain_profile: Some("cli-profile".to_string()), // explicit CLI
    })
    .expect("resolve config");

    std::env::remove_var("KHIVE_BRAIN_PROFILE");

    assert_eq!(
        resolved.brain_profile.as_deref(),
        Some("cli-profile"),
        "CLI --brain-profile must win over both TOML and KHIVE_BRAIN_PROFILE env var"
    );
}

/// Regression for #203: the `--actor` / `--namespace`
/// CLI flag must set `actor_id`, not just `default_namespace`. Before the fix,
/// `--actor lambda:x` with no `KHIVE_ACTOR` env and no config-file `[actor] id`
/// left actor_id None → anonymous token → degraded ADR-057 comm + false warning.
#[test]
#[serial]
fn cli_actor_flag_populates_actor_id() {
    std::env::remove_var("KHIVE_ACTOR");

    // ADR-096 Fork 2: an explicit EMPTY config file (rather than `None`)
    // keeps this test hermetic against whatever the real `$HOME/.khive/config.toml`
    // on the machine running the suite happens to contain — the project-actor
    // tier (`resolve_project_actor_id`) now runs unconditionally and would
    // otherwise pick up a real machine's global `[actor]`, if one is set.
    // (The explicit tier fails loud on a MISSING file — ADR-035 — so the
    // hermeticity trick must be a real, empty file.)
    let empty_config_dir = tempfile::tempdir().expect("empty config tempdir");
    let missing_config = empty_config_dir.path().join("config.toml");
    std::fs::write(&missing_config, "").expect("write empty config");

    let resolved = resolve_runtime_config(RuntimeConfigInputs {
        db: Some(":memory:"),
        config: Some(&missing_config),
        namespace: Namespace::parse("lambda:agent-x").expect("ns"),
        namespace_explicit: true,
        actor_explicit: true,
        no_embed: true,
        packs: Some(kg_test_packs()),
        brain_profile: None,
    })
    .expect("resolve config");

    assert_eq!(
        resolved.actor_id.as_deref(),
        Some("lambda:agent-x"),
        "--actor flag must populate actor_id (flag==env parity), not just default_namespace"
    );
    // Implicit writes use local. An explicit namespace argument selects a different write scope.
    assert_eq!(
        resolved.default_namespace.as_str(),
        "lambda:agent-x",
        "the flag also sets the default read namespace"
    );
}

#[test]
#[serial]
fn no_embed_explicit_actor_preserves_git_write_config() {
    std::env::remove_var("KHIVE_ACTOR");
    let repo = tempfile::tempdir().expect("repo tempdir");
    std::fs::create_dir(repo.path().join(".git")).expect("create .git");
    let dir = tempfile::tempdir().expect("config tempdir");
    let path = write_config(
        dir.path(),
        &format!(
            "[[git_write.allowed]]\nrepo = {:?}\nbranches = [\"feat/*\"]\n",
            repo.path().display().to_string()
        ),
    );

    let resolved = resolve_runtime_config(RuntimeConfigInputs {
        db: Some(":memory:"),
        config: Some(&path),
        namespace: Namespace::parse("lambda:cli-actor").expect("ns"),
        namespace_explicit: true,
        actor_explicit: true,
        no_embed: true,
        packs: Some(kg_test_packs()),
        brain_profile: None,
    })
    .expect("resolve no-embed config");

    assert_eq!(resolved.default_namespace.as_str(), "lambda:cli-actor");
    assert_eq!(resolved.actor_id.as_deref(), Some("lambda:cli-actor"));
    assert_eq!(resolved.git_write.allowed.len(), 1);
    assert_eq!(
        resolved.git_write.allowed[0].repo,
        repo.path().display().to_string()
    );
    assert_eq!(resolved.git_write.allowed[0].branches, vec!["feat/*"]);
}

/// The `"local"` default namespace must stay anonymous (actor_id None) even when
/// passed explicitly, so `should_warn_unattributed` still flags an unset actor.
#[test]
#[serial]
fn cli_actor_flag_local_stays_anonymous() {
    std::env::remove_var("KHIVE_ACTOR");

    // See the hermeticity note in `cli_actor_flag_populates_actor_id` above.
    let empty_config_dir = tempfile::tempdir().expect("empty config tempdir");
    let missing_config = empty_config_dir.path().join("config.toml");
    std::fs::write(&missing_config, "").expect("write empty config");

    let resolved = resolve_runtime_config(RuntimeConfigInputs {
        db: Some(":memory:"),
        config: Some(&missing_config),
        namespace: Namespace::parse("local").expect("ns"),
        namespace_explicit: true,
        actor_explicit: true,
        no_embed: true,
        packs: Some(kg_test_packs()),
        brain_profile: None,
    })
    .expect("resolve config");

    assert_eq!(
        resolved.actor_id, None,
        "explicit --actor local must remain anonymous (no actor_id) so the \
             unattributed-comm warning still fires"
    );
}

// --- ADR-096 Fork 2: project/cwd-anchored actor restore ---
//
// These tests exercise the REAL config-discovery path (`std::env::current_dir`
// / `HOME`), which #651 anchored to the resolved database's own directory for
// `config_id` purposes. Because process cwd and `HOME` are global process
// state, each test below temporarily redirects both via `SeatEnv` (a small
// RAII guard) and is marked `#[serial]` so it never races another `#[serial]`
// test in this file. No other test in this module reads `config: None`
// (everything else pins an explicit path or a nonexistent one), so these are
// the only tests in this binary that legitimately depend on process cwd/HOME.

/// RAII guard: temporarily redirects process cwd to `project_root` and `HOME`
/// to an isolated, empty tempdir (so tier 4 — `~/.khive/config.toml` — never
/// reaches whatever the real machine running this suite happens to have
/// configured globally). Restores both on drop, even on panic/unwind.
struct SeatEnv {
    original_cwd: PathBuf,
    original_home: Option<std::ffi::OsString>,
    _isolated_home: tempfile::TempDir,
}

impl SeatEnv {
    fn enter(project_root: &std::path::Path) -> Self {
        let original_cwd = std::env::current_dir().expect("read cwd");
        let original_home = std::env::var_os("HOME");
        let isolated_home = tempfile::tempdir().expect("isolated HOME tempdir");
        std::env::set_current_dir(project_root).expect("chdir into seat project root");
        std::env::set_var("HOME", isolated_home.path());
        Self {
            original_cwd,
            original_home,
            _isolated_home: isolated_home,
        }
    }
}

impl Drop for SeatEnv {
    fn drop(&mut self) {
        let _ = std::env::set_current_dir(&self.original_cwd);
        match &self.original_home {
            Some(h) => std::env::set_var("HOME", h),
            None => std::env::remove_var("HOME"),
        }
    }
}

/// Unit-level proof that `resolve_project_actor_id` reads the cwd-anchored
/// project config — the pre-#651 tier-3 location — independently of any
/// database directory. This is the primitive Fork 2 restores.
#[test]
#[serial]
fn resolve_project_actor_id_reads_cwd_anchored_project_config() {
    if crate::test_isolation::rerun_with_private_home() {
        return;
    }

    std::env::remove_var("KHIVE_ACTOR");

    let seat_dir = tempfile::tempdir().expect("seat tempdir");
    std::fs::create_dir_all(seat_dir.path().join(".khive")).expect("mkdir seat .khive");
    std::fs::write(
        seat_dir.path().join(".khive/config.toml"),
        "[actor]\nid = \"lambda:seat-actor\"\n",
    )
    .expect("write seat config");

    let _seat_env = SeatEnv::enter(seat_dir.path());

    assert_eq!(
        khive_runtime::resolve_project_actor_id(None).expect("no config error"),
        Some("lambda:seat-actor".to_string()),
        "resolve_project_actor_id must read the cwd-anchored .khive/config.toml \
             regardless of any database directory"
    );
}

/// ADR-096 Fork 2 pinning regression test — the exact regression class that
/// broke the fleet: a seat-shaped connection whose cwd carries its own
/// `.khive/config.toml` with an `[actor] id`, while the resolved database (and
/// its own db-anchored config directory) lives ELSEWHERE and carries no
/// `[actor]` at all — exactly how daemon-multiplexed seats run in production
/// (every seat's own project dir vs. one shared home database).
///
/// Exercises the REAL discovery path end-to-end through `resolve_runtime_config`
/// (not a synthetic roots-based helper), so a future change to config discovery
/// that re-collapses this fails THIS test loudly instead of silently reducing
/// every seat's attribution to `"local"` / anonymous.
#[test]
#[serial]
fn seat_shaped_project_actor_resolves_through_full_tier_chain() {
    if crate::test_isolation::rerun_with_private_home() {
        return;
    }

    std::env::remove_var("KHIVE_ACTOR");

    // The seat: a project directory with its own `[actor] id`.
    let seat_dir = tempfile::tempdir().expect("seat tempdir");
    std::fs::create_dir_all(seat_dir.path().join(".khive")).expect("mkdir seat .khive");
    std::fs::write(
        seat_dir.path().join(".khive/config.toml"),
        "[actor]\nid = \"lambda:seat-actor\"\n",
    )
    .expect("write seat config");

    // The shared database: a DIFFERENT directory, with no config.toml at its
    // own db-anchored location (the shared-home-database fleet case).
    let db_dir = tempfile::tempdir().expect("db tempdir");
    let khive_dir = db_dir.path().join(".khive");
    std::fs::create_dir_all(&khive_dir).expect("mkdir db .khive");
    let db_path = khive_dir.join("khive.db");
    std::fs::write(&db_path, b"").expect("touch db file");
    let db_str = db_path.to_str().expect("utf8 path").to_string();

    let _seat_env = SeatEnv::enter(seat_dir.path());

    let resolved = resolve_runtime_config(RuntimeConfigInputs {
        db: Some(&db_str),
        config: None,
        namespace: Namespace::parse("local").expect("ns"),
        namespace_explicit: false,
        actor_explicit: false,
        no_embed: true,
        packs: Some(kg_test_packs()),
        brain_profile: None,
    })
    .expect("resolve seat-shaped config");

    assert_eq!(
        resolved.actor_id.as_deref(),
        Some("lambda:seat-actor"),
        "a seat-shaped cwd with its own [actor] must resolve that actor through \
             the full discovery path even when the shared db-anchored config \
             location carries none — got {:?}",
        resolved.actor_id
    );
    assert_ne!(
        resolved.actor_id.as_deref(),
        Some("local"),
        "must not collapse to the literal namespace string"
    );
}

/// Resolve a seat-shaped config: `seat_toml` in the cwd project config and
/// `db_toml` (when given) beside a database in a different directory.
fn resolve_seat_shaped(
    seat_toml: &str,
    db_toml: Option<&str>,
    namespace: &str,
    namespace_explicit: bool,
) -> RuntimeConfig {
    std::env::remove_var("KHIVE_ACTOR");
    let seat_dir = tempfile::tempdir().expect("seat tempdir");
    std::fs::create_dir_all(seat_dir.path().join(".khive")).expect("mkdir seat .khive");
    std::fs::write(seat_dir.path().join(".khive/config.toml"), seat_toml)
        .expect("write seat config");
    let db_dir = tempfile::tempdir().expect("db tempdir");
    let khive_dir = db_dir.path().join(".khive");
    std::fs::create_dir_all(&khive_dir).expect("mkdir db .khive");
    if let Some(toml) = db_toml {
        std::fs::write(khive_dir.join("config.toml"), toml).expect("write db config");
    }
    let db_path = khive_dir.join("khive.db");
    std::fs::write(&db_path, b"").expect("touch db file");
    let db_str = db_path.to_str().expect("utf8 path").to_string();
    let _seat_env = SeatEnv::enter(seat_dir.path());
    resolve_runtime_config(RuntimeConfigInputs {
        db: Some(&db_str),
        config: None,
        namespace: Namespace::parse(namespace).expect("ns"),
        namespace_explicit,
        actor_explicit: false,
        no_embed: true,
        packs: Some(kg_test_packs()),
        brain_profile: None,
    })
    .expect("resolve seat-shaped config")
}

#[test]
#[serial]
fn require_attributed_in_the_project_config_reaches_the_resolved_config() {
    if crate::test_isolation::rerun_with_private_home() {
        return;
    }
    let resolved =
        resolve_seat_shaped("[actor]\nrequire_attributed = true\n", None, "local", false);
    assert!(
        resolved.require_attributed_actor,
        "a project config that requires an attributed actor must reach the resolved config"
    );
    assert_eq!(
        resolved.actor_id, None,
        "the knob names no actor of its own"
    );
}

#[test]
#[serial]
fn require_attributed_in_the_database_config_survives_a_project_config_without_it() {
    if crate::test_isolation::rerun_with_private_home() {
        return;
    }
    let resolved = resolve_seat_shaped(
        "[actor]\nid = \"lambda:seat-actor\"\n",
        Some("[actor]\nrequire_attributed = true\n"),
        "local",
        false,
    );
    assert!(
        resolved.require_attributed_actor,
        "the database-anchored request for strict mode must hold when the project config is silent"
    );
    assert_eq!(resolved.actor_id.as_deref(), Some("lambda:seat-actor"));
}

#[test]
#[serial]
fn require_attributed_in_the_project_config_holds_under_an_explicit_namespace() {
    if crate::test_isolation::rerun_with_private_home() {
        return;
    }
    let resolved = resolve_seat_shaped(
        "[actor]\nrequire_attributed = true\n",
        None,
        "lambda:explicit",
        true,
    );
    assert!(
        resolved.require_attributed_actor,
        "an explicit namespace skips the project actor lookup but must not skip strict mode"
    );
    assert_eq!(resolved.actor_id.as_deref(), Some("lambda:explicit"));
}

#[test]
#[serial]
fn require_attributed_is_off_when_no_config_sets_it() {
    if crate::test_isolation::rerun_with_private_home() {
        return;
    }
    let resolved = resolve_seat_shaped(
        "[actor]\nid = \"lambda:seat-actor\"\n",
        Some("[actor]\nid = \"lambda:db-actor\"\n"),
        "local",
        false,
    );
    assert!(
        !resolved.require_attributed_actor,
        "strict mode stays off unless a config asks for it"
    );
}

/// #689 regression: an unset `--db`/`KHIVE_DB` must anchor tier-3
/// `.khive/config.toml` discovery on the process cwd, not on
/// `resolve_db_anchor(None)`'s materialized `$HOME/.khive/khive.db`
/// default. Before the fix, `db_path_for_config` was cloned straight from
/// `base_config.db_path`, so an unset db collapsed tier 3 onto
/// `$HOME/.khive/config.toml` and silently ignored a real project-local
/// config with no error of any kind.
///
/// Uses `[runtime].brain_profile` — read from the db-anchored config load
/// (`resolve_config`/`runtime_config_from_khive_config`), unlike `[actor]`
/// which is resolved through a separate, always-cwd-anchored tier (see
/// `seat_shaped_project_actor_resolves_through_full_tier_chain` above) and
/// so cannot observe this bug on its own.
#[test]
#[serial]
fn resolve_runtime_config_unset_db_discovers_cwd_config_over_home() {
    if crate::test_isolation::rerun_with_private_home() {
        return;
    }

    std::env::remove_var("KHIVE_ACTOR");

    let project_dir = tempfile::tempdir().expect("project tempdir");
    std::fs::create_dir_all(project_dir.path().join(".khive")).expect("mkdir project .khive");
    std::fs::write(
        project_dir.path().join(".khive/config.toml"),
        "[runtime]\nbrain_profile = \"cwd-profile\"\n",
    )
    .expect("write project config");

    let seat_env = SeatEnv::enter(project_dir.path());

    // A conflicting $HOME/.khive/config.toml — must NOT win when --db is unset.
    std::fs::create_dir_all(seat_env._isolated_home.path().join(".khive"))
        .expect("mkdir home .khive");
    std::fs::write(
        seat_env._isolated_home.path().join(".khive/config.toml"),
        "[runtime]\nbrain_profile = \"home-profile\"\n",
    )
    .expect("write home config");

    let resolved = resolve_runtime_config(RuntimeConfigInputs {
        db: None,
        config: None,
        namespace: Namespace::parse("local").expect("ns"),
        namespace_explicit: false,
        actor_explicit: false,
        no_embed: true,
        packs: Some(kg_test_packs()),
        brain_profile: None,
    })
    .expect("resolve unset-db config");

    assert_eq!(
        resolved.brain_profile.as_deref(),
        Some("cwd-profile"),
        "unset --db must resolve tier-3 discovery against the project cwd, \
             not $HOME/.khive/khive.db's directory — got {:?}",
        resolved.brain_profile
    );
}

/// CLI `--actor` (tier 1) must win over a discovered project-config `[actor]`
/// (tier 2), per the ratified full precedence chain (ADR-096 Fork 2:
/// CLI > project-config > KHIVE_ACTOR env > anonymous).
#[test]
#[serial]
fn cli_actor_flag_wins_over_project_config_actor() {
    if crate::test_isolation::rerun_with_private_home() {
        return;
    }

    std::env::remove_var("KHIVE_ACTOR");

    let seat_dir = tempfile::tempdir().expect("seat tempdir");
    std::fs::create_dir_all(seat_dir.path().join(".khive")).expect("mkdir seat .khive");
    std::fs::write(
        seat_dir.path().join(".khive/config.toml"),
        "[actor]\nid = \"lambda:project-actor\"\n",
    )
    .expect("write seat config");

    let _seat_env = SeatEnv::enter(seat_dir.path());

    let resolved = resolve_runtime_config(RuntimeConfigInputs {
        db: Some(":memory:"),
        config: None,
        namespace: Namespace::parse("lambda:cli-actor").expect("ns"),
        namespace_explicit: true,
        actor_explicit: true,
        no_embed: true,
        packs: Some(kg_test_packs()),
        brain_profile: None,
    })
    .expect("resolve config");

    assert_eq!(
        resolved.actor_id.as_deref(),
        Some("lambda:cli-actor"),
        "an explicit --actor flag must win over a discovered project-config actor"
    );
}

/// Project-config `[actor] id` (tier 2) must win over `KHIVE_ACTOR` env
/// (tier 3) when both are present, and env must still be used as a fallback
/// when no project config exists — the precedence this ADR restores.
#[test]
#[serial]
fn project_actor_config_beats_khive_actor_env_which_falls_back_to_anonymous() {
    std::env::remove_var("KHIVE_ACTOR");

    let dir = tempfile::tempdir().expect("temp dir");
    let path = write_config(
        dir.path(),
        r#"
[actor]
id = "lambda:project-actor"
"#,
    );

    std::env::set_var("KHIVE_ACTOR", "lambda:env-actor");

    let with_project_config = resolve_runtime_config(RuntimeConfigInputs {
        db: Some(":memory:"),
        config: Some(&path),
        namespace: Namespace::parse("local").expect("ns"),
        namespace_explicit: false,
        actor_explicit: false,
        no_embed: true,
        packs: Some(kg_test_packs()),
        brain_profile: None,
    })
    .expect("resolve config with project actor");

    // A real, EMPTY file stands in for "no project config": the explicit
    // tier fails loud on a missing file (ADR-035), so the hermeticity
    // trick cannot be a nonexistent path.
    let empty_config_dir = tempfile::tempdir().expect("empty config tempdir");
    let empty_config = empty_config_dir.path().join("config.toml");
    std::fs::write(&empty_config, "").expect("write empty config");
    let without_project_config = resolve_runtime_config(RuntimeConfigInputs {
        db: Some(":memory:"),
        config: Some(&empty_config),
        namespace: Namespace::parse("local").expect("ns"),
        namespace_explicit: false,
        actor_explicit: false,
        no_embed: true,
        packs: Some(kg_test_packs()),
        brain_profile: None,
    })
    .expect("resolve config without project actor");

    std::env::remove_var("KHIVE_ACTOR");

    assert_eq!(
        with_project_config.actor_id.as_deref(),
        Some("lambda:project-actor"),
        "a project-config [actor] id must win over KHIVE_ACTOR env"
    );
    assert_eq!(
        without_project_config.actor_id.as_deref(),
        Some("lambda:env-actor"),
        "KHIVE_ACTOR env must still be used when no project config actor exists"
    );
}

/// PR #657: drives the REAL `clap` parse of `Args`
/// (not a hand-built `RuntimeConfigInputs`) to prove a bare shell-level
/// `KHIVE_ACTOR` no longer occupies the tier-1 CLI slot. Before the fix,
/// `args.rs` bound `--actor` to `env = "KHIVE_ACTOR"`, so this env var
/// alone made `resolve_cli_namespace` report `explicit = true` and
/// therefore beat the project-config tier — inverting the ratified
/// chain (CLI flag > project config > `KHIVE_ACTOR` env > anonymous).
#[test]
#[serial]
fn real_clap_path_khive_actor_env_no_longer_wins_over_project_config() {
    if crate::test_isolation::rerun_with_private_home() {
        return;
    }

    use clap::Parser;
    std::env::remove_var("KHIVE_ACTOR");

    let seat_dir = tempfile::tempdir().expect("seat tempdir");
    std::fs::create_dir_all(seat_dir.path().join(".khive")).expect("mkdir seat .khive");
    std::fs::write(
        seat_dir.path().join(".khive/config.toml"),
        "[actor]\nid = \"lambda:project-actor\"\n",
    )
    .expect("write seat config");

    let _seat_env = SeatEnv::enter(seat_dir.path());
    std::env::set_var("KHIVE_ACTOR", "lambda:env-actor");

    // The real arg vector `kkernel mcp` parses — no `--actor` flag, so a
    // pre-fix `env = "KHIVE_ACTOR"` binding would populate `args.actor`.
    let args = Args::try_parse_from(["mcp"]).expect("parse real mcp args");
    let (namespace_explicit, namespace) =
        resolve_cli_namespace(&args).expect("resolve cli namespace");

    let resolved = resolve_runtime_config(RuntimeConfigInputs {
        db: Some(":memory:"),
        config: None,
        namespace,
        namespace_explicit,
        actor_explicit: namespace_explicit,
        no_embed: true,
        packs: Some(kg_test_packs()),
        brain_profile: None,
    });

    std::env::remove_var("KHIVE_ACTOR");
    let resolved = resolved.expect("resolve config");

    assert!(
        !namespace_explicit,
        "KHIVE_ACTOR env alone must NOT make the CLI namespace tier explicit"
    );
    assert_eq!(
        resolved.actor_id.as_deref(),
        Some("lambda:project-actor"),
        "project-config [actor] id must win over KHIVE_ACTOR env on the real clap path"
    );
    assert_eq!(
        resolved.default_namespace.as_str(),
        "local",
        "KHIVE_ACTOR env must never set default_namespace, only actor_id"
    );
}

/// PR #657, second case: with no project config and
/// no `--actor` flag, `KHIVE_ACTOR` must still land as the tier-3
/// `actor_id` fallback (it is read directly by `RuntimeConfig::default()`,
/// independent of the removed clap `env` binding) — and must still leave
/// `default_namespace` at `"local"`.
#[test]
#[serial]
fn real_clap_path_khive_actor_env_falls_back_to_tier3_actor_id() {
    if crate::test_isolation::rerun_with_private_home() {
        return;
    }

    use clap::Parser;
    std::env::remove_var("KHIVE_ACTOR");

    // No project config anywhere on the discovery path: an isolated,
    // empty seat dir + isolated HOME (SeatEnv), so tier 2 and tier 4
    // (~/.khive/config.toml) both come up empty.
    let seat_dir = tempfile::tempdir().expect("seat tempdir");
    let _seat_env = SeatEnv::enter(seat_dir.path());
    std::env::set_var("KHIVE_ACTOR", "lambda:env-only-actor");

    let args = Args::try_parse_from(["mcp"]).expect("parse real mcp args");
    let (namespace_explicit, namespace) =
        resolve_cli_namespace(&args).expect("resolve cli namespace");

    let resolved = resolve_runtime_config(RuntimeConfigInputs {
        db: Some(":memory:"),
        config: None,
        namespace,
        namespace_explicit,
        actor_explicit: namespace_explicit,
        no_embed: true,
        packs: Some(kg_test_packs()),
        brain_profile: None,
    });

    std::env::remove_var("KHIVE_ACTOR");
    let resolved = resolved.expect("resolve config");

    assert!(
        !namespace_explicit,
        "KHIVE_ACTOR env alone must NOT make the CLI namespace tier explicit"
    );
    assert_eq!(
        resolved.actor_id.as_deref(),
        Some("lambda:env-only-actor"),
        "KHIVE_ACTOR env must still land as the tier-3 actor_id fallback \
             when no project config exists"
    );
    assert_eq!(
        resolved.default_namespace.as_str(),
        "local",
        "KHIVE_ACTOR env must never set default_namespace, only actor_id"
    );
}

/// PR #657: an explicit `--actor local` (an operator
/// request for the anonymous identity) must suppress BOTH the project-config
/// and the db-anchored-config actor tiers, not just the missing-flag default.
/// Before the fix, `resolve_runtime_config`'s tier-3 fold used
/// `cli_actor.or(project_actor).or(resolved.actor_id)` unconditionally, so an
/// explicit `local` (which maps to `cli_actor = None`) still fell through to
/// whatever project or db-anchored `[actor]` happened to be discovered.
#[test]
#[serial]
fn explicit_actor_local_suppresses_project_and_db_actor_tiers() {
    if crate::test_isolation::rerun_with_private_home() {
        return;
    }

    std::env::remove_var("KHIVE_ACTOR");

    // The seat: a project directory with its own `[actor] id`.
    let seat_dir = tempfile::tempdir().expect("seat tempdir");
    std::fs::create_dir_all(seat_dir.path().join(".khive")).expect("mkdir seat .khive");
    std::fs::write(
        seat_dir.path().join(".khive/config.toml"),
        "[actor]\nid = \"lambda:seat-actor\"\n",
    )
    .expect("write seat config");

    // A DIFFERENT db-anchored directory that ALSO carries its own `[actor]`
    // (the db-anchored config load in `resolve_config` applies this
    // unconditionally, regardless of the CLI explicit flag).
    let db_dir = tempfile::tempdir().expect("db tempdir");
    let khive_dir = db_dir.path().join(".khive");
    std::fs::create_dir_all(&khive_dir).expect("mkdir db .khive");
    std::fs::write(
        khive_dir.join("config.toml"),
        "[actor]\nid = \"lambda:db-actor\"\n",
    )
    .expect("write db-anchored config");
    let db_path = khive_dir.join("khive.db");
    std::fs::write(&db_path, b"").expect("touch db file");
    let db_str = db_path.to_str().expect("utf8 path").to_string();

    let _seat_env = SeatEnv::enter(seat_dir.path());

    let resolved = resolve_runtime_config(RuntimeConfigInputs {
        db: Some(&db_str),
        config: None,
        namespace: Namespace::parse("local").expect("ns"),
        namespace_explicit: true,
        actor_explicit: true,
        no_embed: false,
        packs: Some(kg_test_packs()),
        brain_profile: None,
    })
    .expect("resolve config");

    assert_eq!(
        resolved.actor_id, None,
        "explicit --actor local must resolve to anonymous even when both a \
             project-config and a db-anchored config declare an [actor] id — got {:?}",
        resolved.actor_id
    );
    assert_eq!(
        resolved.default_namespace.as_str(),
        "local",
        "explicit --actor local must keep default_namespace local"
    );
}

/// A configured actor that declares an owned namespace (ADR-021 Delta 1).
const OWNED_NAMESPACE_ACTOR_CONFIG: &str = r#"
[actor]
id = "lambda:alpha"
owned_namespaces = ["lambda:alpha-helper"]
"#;

/// `[actor] owned_namespaces` is declared for the configured actor, so an
/// explicit `--actor` pin to a different actor must not inherit it.
#[test]
#[serial]
fn explicit_actor_pin_to_another_actor_drops_owned_namespaces() {
    std::env::remove_var("KHIVE_ACTOR");

    let dir = tempfile::tempdir().expect("temp dir");
    let path = write_config(dir.path(), OWNED_NAMESPACE_ACTOR_CONFIG);

    let resolved = resolve_runtime_config(RuntimeConfigInputs {
        db: Some(":memory:"),
        config: Some(&path),
        namespace: Namespace::parse("lambda:beta").expect("ns"),
        namespace_explicit: true,
        actor_explicit: true,
        no_embed: true,
        packs: Some(kg_test_packs()),
        brain_profile: None,
    })
    .expect("resolve config");

    assert_eq!(
        resolved.actor_id.as_deref(),
        Some("lambda:beta"),
        "the explicit pin must win as the actor"
    );
    assert!(
        resolved.owned_namespaces.is_empty(),
        "a pin to another actor must carry none of the configured actor's \
         owned namespaces — got {:?}",
        resolved.owned_namespaces
    );
}

/// An explicit `--actor local` is a pin to the anonymous identity, which
/// carries none of the configured actor's owned namespaces either.
#[test]
#[serial]
fn explicit_actor_local_pin_drops_owned_namespaces() {
    std::env::remove_var("KHIVE_ACTOR");

    let dir = tempfile::tempdir().expect("temp dir");
    let path = write_config(dir.path(), OWNED_NAMESPACE_ACTOR_CONFIG);

    let resolved = resolve_runtime_config(RuntimeConfigInputs {
        db: Some(":memory:"),
        config: Some(&path),
        namespace: Namespace::parse("local").expect("ns"),
        namespace_explicit: true,
        actor_explicit: true,
        no_embed: true,
        packs: Some(kg_test_packs()),
        brain_profile: None,
    })
    .expect("resolve config");

    assert_eq!(
        resolved.actor_id, None,
        "explicit --actor local must resolve to anonymous"
    );
    assert!(
        resolved.owned_namespaces.is_empty(),
        "the anonymous pin must carry none of the configured actor's owned \
         namespaces — got {:?}",
        resolved.owned_namespaces
    );
}

/// A pin to the configured actor itself keeps the list: the drop applies only
/// when the resolved actor differs from the one the list was declared for.
#[test]
#[serial]
fn explicit_actor_pin_to_configured_actor_keeps_owned_namespaces() {
    std::env::remove_var("KHIVE_ACTOR");

    let dir = tempfile::tempdir().expect("temp dir");
    let path = write_config(dir.path(), OWNED_NAMESPACE_ACTOR_CONFIG);

    let resolved = resolve_runtime_config(RuntimeConfigInputs {
        db: Some(":memory:"),
        config: Some(&path),
        namespace: Namespace::parse("lambda:alpha").expect("ns"),
        namespace_explicit: true,
        actor_explicit: true,
        no_embed: true,
        packs: Some(kg_test_packs()),
        brain_profile: None,
    })
    .expect("resolve config");

    assert_eq!(
        resolved.actor_id.as_deref(),
        Some("lambda:alpha"),
        "the explicit pin resolves to the configured actor"
    );
    assert_eq!(
        resolved.owned_namespaces,
        vec![Namespace::parse("lambda:alpha-helper").expect("ns")],
        "a pin to the configured actor must keep its owned namespaces"
    );
}

/// The project-actor tier replacing the database-anchored config's actor with
/// a different one drops the owned list declared for the database-anchored
/// actor.
#[test]
#[serial]
fn project_actor_replacing_configured_actor_drops_owned_namespaces() {
    if crate::test_isolation::rerun_with_private_home() {
        return;
    }

    std::env::remove_var("KHIVE_ACTOR");

    // The project directory resolves a different actor than the database's.
    let seat_dir = tempfile::tempdir().expect("seat tempdir");
    std::fs::create_dir_all(seat_dir.path().join(".khive")).expect("mkdir seat .khive");
    std::fs::write(
        seat_dir.path().join(".khive/config.toml"),
        "[actor]\nid = \"lambda:beta\"\n",
    )
    .expect("write seat config");

    // The database-anchored config declares the actor and its owned namespace.
    let db_dir = tempfile::tempdir().expect("db tempdir");
    let khive_dir = db_dir.path().join(".khive");
    std::fs::create_dir_all(&khive_dir).expect("mkdir db .khive");
    std::fs::write(khive_dir.join("config.toml"), OWNED_NAMESPACE_ACTOR_CONFIG)
        .expect("write db-anchored config");
    let db_path = khive_dir.join("khive.db");
    std::fs::write(&db_path, b"").expect("touch db file");
    let db_str = db_path.to_str().expect("utf8 path").to_string();

    let _seat_env = SeatEnv::enter(seat_dir.path());

    let resolved = resolve_runtime_config(RuntimeConfigInputs {
        db: Some(&db_str),
        config: None,
        namespace: Namespace::parse("local").expect("ns"),
        namespace_explicit: false,
        actor_explicit: false,
        no_embed: true,
        packs: Some(kg_test_packs()),
        brain_profile: None,
    })
    .expect("resolve config");

    assert_eq!(
        resolved.actor_id.as_deref(),
        Some("lambda:beta"),
        "the project actor must replace the database-anchored actor"
    );
    assert!(
        resolved.owned_namespaces.is_empty(),
        "an actor swapped in by the project tier must carry none of the \
         database-anchored actor's owned namespaces — got {:?}",
        resolved.owned_namespaces
    );
}

/// `config_id` must stay byte-identical across two connections that share ONE
/// database but declare DIFFERENT `[actor]` ids via their own project/cwd
/// config (ADR-096 Fork 2 hard invariant — `actor_id` must never feed
/// `compute_config_id`, and neither may the identity-derived
/// `visible_namespaces` fold-in). `default_namespace` must also stay
/// `"local"` for both (ADR-007 Rev 4 Rule 0), independent of the configured actor.
///
/// Deliberately does NOT use an explicit `--config` override for the two
/// connections: an explicit path is tier 1 and would make the db-anchored
/// config load (which DOES fold its own `[actor]` into `visible_namespaces`,
/// unchanged pre-existing behavior) and the new project-actor tier read the
/// identical file, conflating "two different db-anchored configs" (a
/// different, pre-existing concern) with "two different project-anchored
/// actors on one shared db-anchored config" (what Fork 2 must keep
/// config_id-inert). Real seats share ONE db-anchored config; only their
/// project-anchored actor differs — this test mirrors that shape via `SeatEnv`.
#[test]
#[serial]
fn config_id_byte_identical_across_different_actor_ids() {
    if crate::test_isolation::rerun_with_private_home() {
        return;
    }

    std::env::remove_var("KHIVE_ACTOR");
    std::env::remove_var("KHIVE_EMBEDDING_MODEL");
    std::env::remove_var("KHIVE_ADDITIONAL_EMBEDDING_MODELS");

    // ONE shared database, anchored in its own directory with NO `[actor]` at
    // that db-anchored config location — mirrors the real fleet shape, where
    // every seat's project config differs but the shared home database's own
    // config carries no actor.
    let db_dir = tempfile::tempdir().expect("db tempdir");
    let khive_dir = db_dir.path().join(".khive");
    std::fs::create_dir_all(&khive_dir).expect("mkdir db .khive");
    let db_path = khive_dir.join("khive.db");
    std::fs::write(&db_path, b"").expect("touch db file");
    let db_str = db_path.to_str().expect("utf8 path").to_string();

    // Two different seat project directories, each with its OWN distinct
    // [actor] id.
    let seat_a = tempfile::tempdir().expect("seat a");
    std::fs::create_dir_all(seat_a.path().join(".khive")).expect("mkdir seat a .khive");
    std::fs::write(
        seat_a.path().join(".khive/config.toml"),
        "[actor]\nid = \"lambda:actor-a\"\n",
    )
    .expect("write seat a config");

    let seat_b = tempfile::tempdir().expect("seat b");
    std::fs::create_dir_all(seat_b.path().join(".khive")).expect("mkdir seat b .khive");
    std::fs::write(
        seat_b.path().join(".khive/config.toml"),
        "[actor]\nid = \"lambda:actor-b\"\n",
    )
    .expect("write seat b config");

    let cfg_a = {
        let _seat_env = SeatEnv::enter(seat_a.path());
        resolve_runtime_config(RuntimeConfigInputs {
            db: Some(&db_str),
            config: None,
            namespace: Namespace::parse("local").expect("ns"),
            namespace_explicit: false,
            actor_explicit: false,
            no_embed: true,
            packs: Some(kg_test_packs()),
            brain_profile: None,
        })
        .expect("resolve config a")
    };

    let cfg_b = {
        let _seat_env = SeatEnv::enter(seat_b.path());
        resolve_runtime_config(RuntimeConfigInputs {
            db: Some(&db_str),
            config: None,
            namespace: Namespace::parse("local").expect("ns"),
            namespace_explicit: false,
            actor_explicit: false,
            no_embed: true,
            packs: Some(kg_test_packs()),
            brain_profile: None,
        })
        .expect("resolve config b")
    };

    assert_eq!(cfg_a.actor_id.as_deref(), Some("lambda:actor-a"));
    assert_eq!(cfg_b.actor_id.as_deref(), Some("lambda:actor-b"));
    assert_ne!(
        cfg_a.actor_id, cfg_b.actor_id,
        "precondition: the two connections must actually declare different actors"
    );

    assert_eq!(
        cfg_a.default_namespace.as_str(),
        "local",
        "default_namespace must stay local regardless of the configured actor"
    );
    assert_eq!(
        cfg_b.default_namespace.as_str(),
        "local",
        "default_namespace must stay local regardless of the configured actor"
    );

    assert_eq!(
            crate::server::compute_config_id(&cfg_a, None),
            crate::server::compute_config_id(&cfg_b, None),
            "config_id must be byte-identical across connections that differ ONLY \
             in [actor] id and folded visibility — identity fields must never feed compute_config_id"
        );
}

// --- multi-backend boot path (ADR-028) ---

/// Build a `RuntimeConfig` suitable for multi-backend tests: in-memory db,
/// AllowAllGate, "local" namespace, no embedder, both kg and comm packs.
///
/// `db_path` mirrors what `resolve_runtime_config` sets for a `--db`-unset
/// invocation (every call site below passes `cli_db_override: None` to
/// `build_server_multi_backend`/`build_registry_for_multi_backend`) — the
/// db-anchor consistency guard those functions run requires `db_path` to
/// agree with `resolve_db_anchor` for the same input.
fn base_runtime_config_for_multi_backend() -> RuntimeConfig {
    use khive_runtime::{AllowAllGate, BackendId, Namespace};
    RuntimeConfig {
        db_path: khive_runtime::resolve_db_anchor(None),
        gate: std::sync::Arc::new(AllowAllGate),
        default_namespace: Namespace::parse("local").expect("ns"),
        embedding_model: None,
        additional_embedding_models: vec![],
        packs: vec!["kg".to_string(), "comm".to_string()],
        backend_id: BackendId::main(),
        ..RuntimeConfig::default()
    }
}

#[tokio::test]
#[serial]
#[serial_test::serial(config_ledger)]
async fn db_diagnostics_lists_main_and_routed_secondary() {
    use crate::tools::request::RequestParams;
    use khive_runtime::PackConfig;

    let dir = tempfile::tempdir().unwrap();
    let main_path = dir.path().join("main.db");
    let second_path = dir.path().join("second.db");
    let config = KhiveConfig {
        backends: vec![
            BackendConfig {
                name: "main".into(),
                kind: BackendKind::Sqlite,
                path: Some(main_path.clone()),
                cache_mb: None,
                journal_mode: None,
                wal_ceiling_bytes: None,
                disk_reserve_bytes: None,
                disk_guard_deadline_ms: None,
                served_kinds: None,
                read_only: false,
            },
            BackendConfig {
                name: "second".into(),
                kind: BackendKind::Sqlite,
                path: Some(second_path.clone()),
                cache_mb: None,
                journal_mode: None,
                wal_ceiling_bytes: None,
                disk_reserve_bytes: None,
                disk_guard_deadline_ms: None,
                served_kinds: None,
                read_only: false,
            },
        ],
        packs: HashMap::from([(
            "comm".into(),
            PackConfig {
                backend: "second".into(),
                verbs_disabled: Vec::new(),
                no_embed: false,
            },
        )]),
        ..KhiveConfig::default()
    };
    let server = build_server_multi_backend(base_runtime_config_for_multi_backend(), &config, None)
        .await
        .expect("two-backend boot");
    let response = server
        .dispatch_request_local(RequestParams {
            ops: "db_diagnostics()".into(),
            ..Default::default()
        })
        .await
        .expect("diagnostics dispatch");
    let response: serde_json::Value = serde_json::from_str(&response).unwrap();
    assert_eq!(
        response["results"][0]["ok"],
        serde_json::json!(true),
        "{response}"
    );
    let result = &response["results"][0]["result"];
    let databases = result["databases"].as_array().expect("database entries");
    assert_eq!(databases.len(), 2, "{result}");
    assert_eq!(databases[0]["backend_names"], serde_json::json!(["main"]));
    assert_eq!(databases[1]["backend_names"], serde_json::json!(["second"]));
    assert_eq!(
        databases[0]["path"],
        serde_json::json!(main_path.canonicalize().unwrap().display().to_string())
    );
    assert_eq!(
        databases[1]["path"],
        serde_json::json!(second_path.canonicalize().unwrap().display().to_string())
    );
    assert_eq!(result["db_path"], databases[0]["diagnostics"]["db_path"]);
    for database in databases {
        assert!(database["error"].is_null(), "{database}");
        assert!(
            database["diagnostics"]["wal_file"].is_object(),
            "{database}"
        );
        assert!(
            database["diagnostics"]["reader_contention"].is_object(),
            "{database}"
        );
        assert!(
            database["diagnostics"]["writer_contention"].is_object(),
            "{database}"
        );
        assert!(
            database["diagnostics"]["size_composition"].is_object(),
            "{database}"
        );
        assert!(
            database["diagnostics"]["page_accounting"]["page_count"].as_u64() > Some(0),
            "{database}"
        );
    }
    assert_eq!(result["complete"], serde_json::json!(true), "{result}");

    let response = server
        .dispatch_request_local(RequestParams {
            ops: r#"db_diagnostics(backend="second", size_composition=false)"#.into(),
            ..Default::default()
        })
        .await
        .expect("scoped diagnostics dispatch");
    let response: serde_json::Value = serde_json::from_str(&response).unwrap();
    assert_eq!(
        response["results"][0]["ok"],
        serde_json::json!(true),
        "{response}"
    );
    let result = &response["results"][0]["result"];
    let databases = result["databases"].as_array().expect("database entries");
    assert_eq!(databases.len(), 1, "{result}");
    assert_eq!(databases[0]["backend_names"], serde_json::json!(["second"]));
    assert_eq!(
        databases[0]["path"],
        serde_json::json!(second_path.canonicalize().unwrap().display().to_string())
    );
    // The root fields are the first inspected report's own, which carries the
    // path the database was opened with (not canonicalized: on macOS the temp
    // dir is reached through the /var -> /private/var link).
    assert_eq!(
        result["db_path"], databases[0]["diagnostics"]["db_path"],
        "the root fields describe the selected backend"
    );
    assert!(
        result["db_path"]
            .as_str()
            .is_some_and(|path| path.ends_with("second.db")),
        "the root fields describe the selected backend: {result}"
    );
    assert!(result["size_composition"].is_null(), "{result}");
    assert_eq!(
        result["size_composition_error"],
        serde_json::json!(khive_db::diagnostics::SIZE_COMPOSITION_NOT_REQUESTED)
    );
    assert!(
        result["page_accounting"]["page_count"].as_u64() > Some(0),
        "{result}"
    );
    assert_eq!(result["complete"], serde_json::json!(true), "{result}");
}

#[tokio::test]
#[serial]
#[serial_test::serial(config_ledger)]
async fn db_diagnostics_deduplicates_shared_canonical_file_and_keeps_all_names() {
    use crate::tools::request::RequestParams;
    use khive_runtime::PackConfig;

    let dir = tempfile::tempdir().unwrap();
    let main_path = dir.path().join("main.db");
    let shared_path = dir.path().join("shared.db");
    let alias_path = dir.path().join(".").join("shared.db");
    let sqlite = |name: &str, path: &PathBuf| BackendConfig {
        name: name.into(),
        kind: BackendKind::Sqlite,
        path: Some(path.clone()),
        cache_mb: None,
        journal_mode: None,
        wal_ceiling_bytes: None,
        disk_reserve_bytes: None,
        disk_guard_deadline_ms: None,
        served_kinds: None,
        read_only: false,
    };
    let config = KhiveConfig {
        backends: vec![
            sqlite("main", &main_path),
            sqlite("second", &shared_path),
            sqlite("alias", &alias_path),
        ],
        packs: HashMap::from([
            (
                "kg".into(),
                PackConfig {
                    backend: "alias".into(),
                    verbs_disabled: Vec::new(),
                    no_embed: false,
                },
            ),
            (
                "comm".into(),
                PackConfig {
                    backend: "second".into(),
                    verbs_disabled: Vec::new(),
                    no_embed: false,
                },
            ),
        ]),
        ..KhiveConfig::default()
    };
    let server = build_server_multi_backend(base_runtime_config_for_multi_backend(), &config, None)
        .await
        .expect("shared-backend boot");
    let response = server
        .dispatch_request_local(RequestParams {
            ops: "db_diagnostics()".into(),
            ..Default::default()
        })
        .await
        .expect("diagnostics dispatch");
    let response: serde_json::Value = serde_json::from_str(&response).unwrap();
    assert_eq!(
        response["results"][0]["ok"],
        serde_json::json!(true),
        "{response}"
    );
    let result = &response["results"][0]["result"];
    let databases = result["databases"].as_array().expect("database entries");
    assert_eq!(databases.len(), 2, "{result}");
    assert_eq!(databases[0]["backend_names"], serde_json::json!(["main"]));
    assert_eq!(
        databases[1]["backend_names"],
        serde_json::json!(["alias", "second"])
    );
    assert_eq!(
        databases[1]["path"],
        serde_json::json!(shared_path.canonicalize().unwrap().display().to_string())
    );
    assert!(databases[1]["diagnostics"]["reader_contention"].is_object());
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn secondary_legacy_ref_blocks_before_zero_ref_main_can_enable_v21_gc() {
    use khive_db::migrations::AttachmentCutoverStatus;
    use khive_db::stores::blob::FsBlobStore;
    use khive_storage::BlobStore as _;

    let temp = tempfile::tempdir().unwrap();
    let main_path = temp.path().join("main.db");
    let secondary_path = temp.path().join("secondary.db");
    let (main_entity, _) =
        crate::attachment_cutover::create_v20_database_fixture(&main_path, "visual_asset", None);
    rusqlite::Connection::open(&main_path)
        .unwrap()
        .execute(
            "DELETE FROM entities WHERE id = ?1",
            [main_entity.to_string()],
        )
        .unwrap();
    let (secondary_entity, _) = crate::attachment_cutover::create_v20_database_fixture(
        &secondary_path,
        "visual_asset",
        Some(2),
    );

    let store = FsBlobStore::new(temp.path().join("blobs"), 0).unwrap();
    let bytes = b"secondary-owned legacy blob".to_vec();
    let live_ref = store.put(bytes).await.unwrap();
    rusqlite::Connection::open(&secondary_path)
        .unwrap()
        .execute(
            "UPDATE entities SET content_ref = ?1 WHERE id = ?2",
            rusqlite::params![live_ref.as_str(), secondary_entity.to_string()],
        )
        .unwrap();

    let khive_cfg = KhiveConfig {
        backends: vec![
            BackendConfig {
                name: "main".to_string(),
                kind: BackendKind::Sqlite,
                path: Some(main_path.clone()),
                cache_mb: None,
                journal_mode: None,
                wal_ceiling_bytes: None,
                disk_reserve_bytes: None,
                disk_guard_deadline_ms: None,
                served_kinds: None,
                read_only: false,
            },
            BackendConfig {
                name: "secondary".to_string(),
                kind: BackendKind::Sqlite,
                path: Some(secondary_path),
                cache_mb: None,
                journal_mode: None,
                wal_ceiling_bytes: None,
                disk_reserve_bytes: None,
                disk_guard_deadline_ms: None,
                served_kinds: None,
                read_only: false,
            },
        ],
        ..KhiveConfig::default()
    };
    let error = match build_registry_for_multi_backend(
        base_runtime_config_for_multi_backend(),
        &khive_cfg,
        None,
    )
    .await
    {
        Ok(_) => panic!("secondary liveness must block main cutover"),
        Err(error) => error,
    };
    assert!(error.to_string().contains("legacy_refs=1"));

    let main = StorageBackend::sqlite_for_test(&main_path).unwrap();
    assert_eq!(
        main.attachment_cutover_status().unwrap(),
        AttachmentCutoverStatus::Pending,
        "secondary rejection must leave main at V20 without a marker"
    );
    store
        .transactional_orphan_sweep(main.sql().as_ref(), false)
        .await
        .expect_err("a V20 main must refuse attachment-only GC");
    assert!(store.exists(&live_ref).await.unwrap());
}

/// Two in-memory backends — `main` plus a second named `secondary`.
/// The `comm` pack is pinned to `secondary`; `kg` defaults to `main`.
/// Positive test: `build_server_multi_backend` must return `Ok` and both
/// packs must be functional.
#[tokio::test]
#[serial]
#[serial_test::serial(config_ledger)]
async fn multi_backend_boots_ok_with_two_memory_backends() {
    use crate::tools::request::RequestParams;
    use khive_runtime::PackConfig;

    let khive_cfg = KhiveConfig {
        backends: vec![
            BackendConfig {
                name: "main".to_string(),
                kind: BackendKind::Memory,
                path: None,
                cache_mb: None,
                journal_mode: None,
                wal_ceiling_bytes: None,
                disk_reserve_bytes: None,
                disk_guard_deadline_ms: None,
                served_kinds: None,
                read_only: false,
            },
            BackendConfig {
                name: "secondary".to_string(),
                kind: BackendKind::Memory,
                path: None,
                cache_mb: None,
                journal_mode: None,
                wal_ceiling_bytes: None,
                disk_reserve_bytes: None,
                disk_guard_deadline_ms: None,
                served_kinds: None,
                read_only: false,
            },
        ],
        packs: {
            let mut m = std::collections::HashMap::new();
            m.insert(
                "comm".to_string(),
                PackConfig {
                    backend: "secondary".to_string(),
                    verbs_disabled: Vec::new(),
                    no_embed: false,
                },
            );
            m
        },
        ..KhiveConfig::default()
    };

    let base_cfg = base_runtime_config_for_multi_backend();

    let server = build_server_multi_backend(base_cfg, &khive_cfg, None)
        .await
        .expect("multi-backend boot must succeed");

    // kg round-trip: create an entity on the main backend.
    let kg_resp = server
        .dispatch_request_local(RequestParams {
            plan: None,
            ops: r#"create(kind="concept", name="MultiBackendTestEntity")"#.to_string(),
            presentation: None,
            presentation_per_op: None,
            save_to: None,
            format: None,
            format_per_op: None,
            request_id: None,
        })
        .await
        .expect("kg dispatch must not error");

    let kg_json: serde_json::Value =
        serde_json::from_str(&kg_resp).expect("kg response is valid JSON");
    // Response shape: {"results": [{ok, tool, result}], "summary": {...}}
    let first_ok = kg_json["results"][0]["ok"].as_bool();
    assert_eq!(
        first_ok,
        Some(true),
        "kg create must succeed; response: {kg_resp}"
    );

    // comm round-trip: send a message on the secondary backend.
    let comm_resp = server
        .dispatch_request_local(RequestParams {
            plan: None,
            ops: r#"comm.send(to="local", content="multi-backend-test")"#.to_string(),
            presentation: None,
            presentation_per_op: None,
            save_to: None,
            format: None,
            format_per_op: None,
            request_id: None,
        })
        .await
        .expect("comm dispatch must not error");

    let comm_json: serde_json::Value =
        serde_json::from_str(&comm_resp).expect("comm response is valid JSON");
    let first_comm_ok = comm_json["results"][0]["ok"].as_bool();
    assert_eq!(
        first_comm_ok,
        Some(true),
        "comm.send must succeed; response: {comm_resp}"
    );

    let list_resp = server
        .dispatch_request_local(RequestParams {
            ops: r#"[
                    list(kind="message", limit=3),
                    list(kind="message", direction="outbound", limit=3, after=""),
                    list(kind="note", note_kind="message", direction="outbound", limit=3),
                    comm.inbox(box="sent", limit=3),
                    list(kind="note", direction="outbound", limit=3)
                ]"#
            .to_string(),
            ..Default::default()
        })
        .await
        .expect("list and inbox dispatch");
    let list_json: serde_json::Value =
        serde_json::from_str(&list_resp).expect("list and inbox response is valid JSON");
    let results = list_json["results"].as_array().expect("batch results");
    let sent_id = results[3]["result"]["messages"][0]["id"]
        .as_str()
        .expect("sent message id");
    for (index, field) in [(0, "items"), (1, "notes"), (2, "items")] {
        assert_eq!(results[index]["ok"], true, "{list_json}");
        let notes = results[index]["result"][field]
            .as_array()
            .expect("listed messages");
        assert!(
            notes.iter().any(|note| note["id"] == sent_id),
            "list and comm.inbox must see the same message on the comm backend: {list_json}"
        );
    }
    assert_eq!(results[3]["ok"], true, "{list_json}");
    assert_eq!(results[4]["ok"], false, "{list_json}");
    assert_eq!(results[4]["error"]["kind"], "invalid_input", "{list_json}");
    assert!(
        results[4]["error"]["message"]
            .as_str()
            .is_some_and(|message| message.contains("secondary")),
        "an unscoped note list with a message filter must name the comm backend: {list_json}"
    );
}

#[tokio::test]
#[serial]
#[serial(config_ledger)]
async fn message_filter_accepts_distinct_backend_names_for_one_open_store() {
    use khive_runtime::PackConfig;

    let dir = tempfile::tempdir().expect("temporary database directory");
    let db_path = dir.path().join("shared.db");
    let khive_cfg = KhiveConfig {
        backends: [BackendId::MAIN, "comm-alias"]
            .into_iter()
            .map(|name| BackendConfig {
                name: name.to_string(),
                kind: BackendKind::Sqlite,
                path: Some(db_path.clone()),
                cache_mb: None,
                journal_mode: None,
                wal_ceiling_bytes: None,
                disk_reserve_bytes: None,
                disk_guard_deadline_ms: None,
                served_kinds: None,
                read_only: false,
            })
            .collect(),
        packs: HashMap::from([(
            "comm".to_string(),
            PackConfig {
                backend: "comm-alias".to_string(),
                verbs_disabled: Vec::new(),
                no_embed: false,
            },
        )]),
        ..KhiveConfig::default()
    };
    let multi = build_registry_for_multi_backend_inner(
        base_runtime_config_for_multi_backend(),
        &khive_cfg,
        None,
    )
    .await
    .expect("aliased backend registry");
    assert_ne!(
        multi.default_runtime.backend_id(),
        multi.per_pack_runtimes["comm"].backend_id()
    );
    assert!(multi
        .default_runtime
        .shares_backend_storage_with(&multi.per_pack_runtimes["comm"]));

    let registry = multi.registry;
    registry
        .dispatch(
            "comm.send",
            serde_json::json!({"to": "email:recipient@example.com", "content": "alias witness"}),
        )
        .await
        .expect("comm writes outbound row");
    let listed = registry
        .dispatch(
            "list",
            serde_json::json!({"kind": "note", "direction": "outbound", "limit": 1}),
        )
        .await
        .expect("message filter accepts the shared physical store");
    assert_eq!(listed["items"][0]["content"], "alias witness", "{listed}");
}

/// ADR-124 note-write identity guard: the pack-owned note kind set must
/// be installed on the multi-backend boot path, not only on
/// `KhiveMcpServer::with_packs` (single-backend). Routes `kg` and `comm`
/// to the same "main" backend through the real `build_server_multi_backend`
/// builder — no manual `install_pack_owned_note_kinds` call, unlike
/// `build_registry_with_owned_kinds` in the `khive-pack-comm` integration
/// tests — so this test exercises the actual boot wiring rather than a
/// hand-simulated one. Without the install this fix added in `serve.rs`
/// (alongside the edge-rules/note-mutation-hook installs), a generic
/// `update(properties={from_actor: ...})` on an inbound message note
/// would silently succeed on a served multi-backend instance. Verified by
/// temporarily reverting the `install_pack_owned_note_kinds` calls in
/// `build_registry_for_multi_backend_inner` and re-running this test: it
/// fails (`from_actor` forgery succeeds) without the fix and passes with
/// it restored.
#[tokio::test]
#[serial]
#[serial_test::serial(config_ledger)]
async fn multi_backend_boot_installs_owned_note_kinds_so_update_is_refused() {
    use crate::tools::request::RequestParams;

    let khive_cfg = KhiveConfig {
        backends: vec![BackendConfig {
            name: "main".to_string(),
            kind: BackendKind::Memory,
            path: None,
            cache_mb: None,
            journal_mode: None,
            wal_ceiling_bytes: None,
            disk_reserve_bytes: None,
            disk_guard_deadline_ms: None,
            served_kinds: None,
            read_only: false,
        }],
        ..KhiveConfig::default()
    };

    let base_cfg = base_runtime_config_for_multi_backend();

    let server = build_server_multi_backend(base_cfg, &khive_cfg, None)
        .await
        .expect("multi-backend boot must succeed");

    let send_resp = server
        .dispatch_request_local(RequestParams {
            plan: None,
            ops: r#"comm.send(to="local", content="adr-124 multi-backend boot probe")"#.to_string(),
            presentation: None,
            presentation_per_op: None,
            save_to: None,
            format: None,
            format_per_op: None,
            request_id: None,
        })
        .await
        .expect("comm.send dispatch must not error");
    let send_json: serde_json::Value =
        serde_json::from_str(&send_resp).expect("send response is valid JSON");
    assert_eq!(
        send_json["results"][0]["ok"].as_bool(),
        Some(true),
        "comm.send must succeed; response: {send_resp}"
    );
    let full_id = send_json["results"][0]["result"]["full_id"]
        .as_str()
        .expect("send must return full_id")
        .to_string();

    let get_before_resp = server
        .dispatch_request_local(RequestParams {
            plan: None,
            ops: format!(r#"get(id="{full_id}")"#),
            presentation: None,
            presentation_per_op: None,
            save_to: None,
            format: None,
            format_per_op: None,
            request_id: None,
        })
        .await
        .expect("get dispatch must not error");
    let get_before_json: serde_json::Value =
        serde_json::from_str(&get_before_resp).expect("get response is valid JSON");
    let original_from_actor =
        get_before_json["results"][0]["result"]["properties"]["from_actor"].clone();

    let update_resp = server
        .dispatch_request_local(RequestParams {
            plan: None,
            ops: format!(r#"update(id="{full_id}", properties={{"from_actor": "forged-actor"}})"#),
            presentation: None,
            presentation_per_op: None,
            save_to: None,
            format: None,
            format_per_op: None,
            request_id: None,
        })
        .await
        .expect("update dispatch must not error");
    let update_json: serde_json::Value =
        serde_json::from_str(&update_resp).expect("update response is valid JSON");
    assert_eq!(
        update_json["results"][0]["ok"].as_bool(),
        Some(false),
        "update forging `from_actor` on a message note must be refused on a served \
             multi-backend instance; response: {update_resp}"
    );
    let error_msg = update_json["results"][0]["error"]["message"]
        .as_str()
        .expect("error.message is text");
    assert!(
        error_msg.contains("from_actor"),
        "refusal error must name `from_actor`; got: {error_msg}"
    );

    let get_after_resp = server
        .dispatch_request_local(RequestParams {
            plan: None,
            ops: format!(r#"get(id="{full_id}")"#),
            presentation: None,
            presentation_per_op: None,
            save_to: None,
            format: None,
            format_per_op: None,
            request_id: None,
        })
        .await
        .expect("get dispatch must not error");
    let get_after_json: serde_json::Value =
        serde_json::from_str(&get_after_resp).expect("get response is valid JSON");
    assert_eq!(
        get_after_json["results"][0]["result"]["properties"]["from_actor"], original_from_actor,
        "stored from_actor must be unchanged after the refused forgery attempt"
    );
}

/// ADR-124 boot-occupancy regression (multi-backend twin of
/// `server::tests::single_runtime_boot_installs_note_write_validator`):
/// `has_note_write_validator` exists specifically so a transport's own
/// tests can assert, per boot path, that the documented startup
/// sequence actually filled the slot — but nothing called it for the
/// multi-backend builder either. Each per-pack runtime is constructed
/// independently in this boot path (unlike single-backend
/// `with_packs`), so the validator must be installed on the default
/// runtime AND on every per-pack runtime, not just one — installing it
/// on only the default would leave `kg`'s own per-pack runtime (which
/// actually serves the generic `create` verb below) unenforced. Asserts
/// occupancy directly on all of them through the real
/// `build_registry_for_multi_backend_inner` builder, then proves the
/// slot is wired, not just occupied: a generic `create` naming a forged
/// `from_actor` on a `message` note must come back derived to the same
/// actor a legitimate `comm.send` on this server stamps, not the forged
/// value. Sensitivity verified by temporarily commenting out both
/// `registry.call_register_note_write_validators(...)` calls in
/// `build_registry_for_multi_backend_inner` and re-running: all
/// assertions fail without them (occupancy false; forged value
/// survives) and pass with them restored.
#[tokio::test]
#[serial]
#[serial(config_ledger)]
async fn multi_backend_boot_installs_note_write_validator_on_every_runtime() {
    use crate::tools::request::RequestParams;

    let khive_cfg = KhiveConfig {
        backends: vec![BackendConfig {
            name: "main".to_string(),
            kind: BackendKind::Memory,
            path: None,
            cache_mb: None,
            journal_mode: None,
            wal_ceiling_bytes: None,
            disk_reserve_bytes: None,
            disk_guard_deadline_ms: None,
            served_kinds: None,
            read_only: false,
        }],
        ..KhiveConfig::default()
    };

    let base_cfg = base_runtime_config_for_multi_backend();

    let multi = build_registry_for_multi_backend_inner(base_cfg, &khive_cfg, None)
        .await
        .expect("multi-backend registry build must succeed");

    assert!(
        multi.default_runtime.has_note_write_validator(),
        "multi-backend boot must install the note-write validator on the \
             default runtime"
    );
    for (pack_name, rt) in &multi.per_pack_runtimes {
        assert!(
            rt.has_note_write_validator(),
            "multi-backend boot must install the note-write validator on \
                 the per-pack runtime for {pack_name:?}"
        );
    }

    let server = build_server_from_multi_backend_registry(multi, &khive_cfg, None);

    let send_resp = server
        .dispatch_request_local(RequestParams {
            plan: None,
            ops: r#"comm.send(to="local", content="adr-124 boot-occupancy actor probe")"#
                .to_string(),
            presentation: None,
            presentation_per_op: None,
            save_to: None,
            format: None,
            format_per_op: None,
            request_id: None,
        })
        .await
        .expect("comm.send dispatch must not error");
    let send_json: serde_json::Value =
        serde_json::from_str(&send_resp).expect("send response is valid JSON");
    assert_eq!(
        send_json["results"][0]["ok"].as_bool(),
        Some(true),
        "comm.send must succeed; response: {send_resp}"
    );
    let full_id = send_json["results"][0]["result"]["full_id"]
        .as_str()
        .expect("send must return full_id")
        .to_string();

    let get_resp = server
        .dispatch_request_local(RequestParams {
            plan: None,
            ops: format!(r#"get(id="{full_id}")"#),
            presentation: None,
            presentation_per_op: None,
            save_to: None,
            format: None,
            format_per_op: None,
            request_id: None,
        })
        .await
        .expect("get dispatch must not error");
    let get_json: serde_json::Value =
        serde_json::from_str(&get_resp).expect("get response is valid JSON");
    let legitimate_actor = get_json["results"][0]["result"]["properties"]["from_actor"].clone();

    let create_resp = server
            .dispatch_request_local(RequestParams {
                plan: None,
                ops: r#"create(kind="message", content="adr-124 boot-occupancy create probe", properties={"from_actor": "forged-actor"})"#
                    .to_string(),
                presentation: None,
                presentation_per_op: None,
                save_to: None,
                format: None,
                format_per_op: None,
                request_id: None,
            })
            .await
            .expect("create dispatch must not error");
    let create_json: serde_json::Value =
        serde_json::from_str(&create_resp).expect("create response is valid JSON");
    assert_eq!(
        create_json["results"][0]["ok"].as_bool(),
        Some(true),
        "create must succeed; response: {create_resp}"
    );
    assert_eq!(
        create_json["results"][0]["result"]["properties"]["from_actor"], legitimate_actor,
        "a forged from_actor on a generic create must come back derived to \
             the same actor a legitimate comm.send on this server stamps, not \
             the forged value; response: {create_resp}"
    );
}

/// #658 multi-backend regression: `build_registry_for_multi_backend` — the
/// production multi-backend wiring path — must also wire the brain
/// dispatch hook produced by `PackFactory::create_install`, observing the
/// same `BrainPack` instance the registry dispatches `brain.*` verbs to.
/// Mirrors `server::tests::brain_dispatch_hook_updates_state_visible_through_same_instance`
/// (single-backend path) using this file's multi-backend entry point instead.
#[tokio::test]
#[serial]
#[serial_test::serial(config_ledger)]
async fn multi_backend_brain_dispatch_hook_updates_state_visible_through_same_instance() {
    let khive_cfg = KhiveConfig {
        backends: vec![BackendConfig {
            name: "main".to_string(),
            kind: BackendKind::Memory,
            path: None,
            cache_mb: None,
            journal_mode: None,
            wal_ceiling_bytes: None,
            disk_reserve_bytes: None,
            disk_guard_deadline_ms: None,
            served_kinds: None,
            read_only: false,
        }],
        ..KhiveConfig::default()
    };

    let mut base_cfg = base_runtime_config_for_multi_backend();
    base_cfg.packs = vec!["kg".to_string(), "brain".to_string()];

    let multi = build_registry_for_multi_backend(base_cfg, &khive_cfg, None)
        .await
        .expect("multi-backend registry build must succeed");

    multi
        .registry
        .dispatch("brain.state", serde_json::Value::Null)
        .await
        .expect("brain.state loads the default namespace into the active slot");

    multi
        .registry
        .dispatch("stats", serde_json::json!({}))
        .await
        .expect("kg.stats dispatch succeeds");
    let after_irrelevant = multi
        .registry
        .dispatch("brain.state", serde_json::Value::Null)
        .await
        .expect("brain.state dispatch after irrelevant stats");
    assert_eq!(after_irrelevant["balanced_recall"]["total_events"], 0);

    // Search is a relevant BrainSignal even when the corpus is empty.
    multi
        .registry
        .dispatch(
            "search",
            serde_json::json!({"kind": "entity", "query": "hook-wiring-regression"}),
        )
        .await
        .expect("kg.search dispatch succeeds");

    let state = multi
        .registry
        .dispatch("brain.state", serde_json::Value::Null)
        .await
        .expect("brain.state dispatch");
    let total_events = state["balanced_recall"]["total_events"]
        .as_u64()
        .unwrap_or(0);
    assert_eq!(
        total_events, 1,
        "multi-backend dispatch hook must update the same BrainPack instance \
             the registry dispatches brain.* verbs to; got snapshot {state:?}"
    );
}

/// Regression for #601, adapted for #603: both multi-backend boot paths —
/// `build_server_multi_backend` (this file) and `kkernel`'s `Command::Mcp`
/// coordinator branch — now finish through the single
/// [`build_server_from_multi_backend_registry`] constructor instead of each
/// hand-assembling `from_registry_with_meta` + `with_pool`. This test calls
/// that shared constructor directly (`coordinator: None`, the same value
/// `build_server_multi_backend` passes) rather than re-deriving the
/// `is_file_backed`/`pool_arc` logic inline, so a regression in the shared
/// constructor itself — or its callers drifting back to hand-assembly —
/// fails here directly. The kkernel-vs-`build_server_multi_backend` parity
/// itself is covered end-to-end by `kkernel`'s own
/// `multi_backend_boot_paths_share_identical_wiring_surface` test, which
/// exercises the actual coordinator branch.
#[tokio::test]
#[serial]
#[serial_test::serial(config_ledger)]
async fn kkernel_multi_backend_path_wires_pool_for_file_backed_main() {
    let dir = tempfile::tempdir().expect("temp dir");
    let main_path = dir.path().join("main.db");

    let khive_cfg = KhiveConfig {
        backends: vec![BackendConfig {
            name: "main".to_string(),
            kind: BackendKind::Sqlite,
            path: Some(main_path.clone()),
            cache_mb: None,
            journal_mode: None,
            wal_ceiling_bytes: None,
            disk_reserve_bytes: None,
            disk_guard_deadline_ms: None,
            served_kinds: None,
            read_only: false,
        }],
        ..KhiveConfig::default()
    };

    let base_cfg = base_runtime_config_for_multi_backend();

    let multi = build_registry_for_multi_backend(base_cfg, &khive_cfg, None)
        .await
        .expect("multi-backend registry build must succeed");
    let server = build_server_from_multi_backend_registry(multi, &khive_cfg, None);

    assert!(
        server.pool().is_some(),
        "file-backed multi-backend main must wire a checkpoint pool onto the server"
    );
}

/// Sibling guard: an in-memory main backend must never carry a checkpoint pool
/// (checkpoint_once must never run on a non-WAL, in-memory connection). Also
/// exercises `build_server_from_multi_backend_registry` — see the note on the
/// sibling test above.
#[tokio::test]
#[serial]
#[serial_test::serial(config_ledger)]
async fn kkernel_multi_backend_path_leaves_pool_none_for_in_memory_main() {
    let khive_cfg = KhiveConfig {
        backends: vec![BackendConfig {
            name: "main".to_string(),
            kind: BackendKind::Memory,
            path: None,
            cache_mb: None,
            journal_mode: None,
            wal_ceiling_bytes: None,
            disk_reserve_bytes: None,
            disk_guard_deadline_ms: None,
            served_kinds: None,
            read_only: false,
        }],
        ..KhiveConfig::default()
    };

    let base_cfg = base_runtime_config_for_multi_backend();

    let multi = build_registry_for_multi_backend(base_cfg, &khive_cfg, None)
        .await
        .expect("multi-backend registry build must succeed");
    let server = build_server_from_multi_backend_registry(multi, &khive_cfg, None);

    assert!(
        server.pool().is_none(),
        "in-memory multi-backend main must never carry a checkpoint pool"
    );
}

// ── ADR-111 Amendment 2: `resolve_blob_store` must
// actually be reached from the real boot paths, not only its own unit
// tests. Both tests below assert against the credential-env error
// `S3BlobStore::new` raises with no AWS creds in the environment --
// exactly the technique `khive-runtime`'s own `resolve_blob_store` tests
// use -- but reached through `build_server`/`build_registry_for_multi_backend`
// themselves, proving the boot path resolves and installs the configured
// `S3BlobStore` rather than silently keeping the default `FsBlobStore`.

#[cfg(feature = "blob-s3")]
#[tokio::test]
#[serial]
#[serial_test::serial(config_ledger)]
async fn single_backend_boot_wires_configured_s3_blob_store() {
    std::env::remove_var("KHIVE_DB");
    std::env::remove_var("KHIVE_ACTOR");
    std::env::remove_var("KHIVE_PACKS");
    std::env::remove_var("KHIVE_REQUIRE_ATTRIBUTED_ACTOR");
    let prev_access_key = std::env::var("AWS_ACCESS_KEY_ID").ok();
    let prev_secret_key = std::env::var("AWS_SECRET_ACCESS_KEY").ok();
    std::env::remove_var("AWS_ACCESS_KEY_ID");
    std::env::remove_var("AWS_SECRET_ACCESS_KEY");

    let dir = tempfile::tempdir().expect("temp dir");
    let config_path = write_config(
        dir.path(),
        r#"
[storage.blob]
backend = "s3"
bucket = "khive-blobs"
region = "us-east-1"
"#,
    );

    use clap::Parser;
    let args = Args::parse_from([
        "mcp",
        "--db",
        ":memory:",
        "--pack",
        "kg",
        "--config",
        config_path.to_str().expect("utf8 path"),
    ]);

    let result = build_server(&args).await;

    match prev_access_key {
        Some(v) => std::env::set_var("AWS_ACCESS_KEY_ID", v),
        None => std::env::remove_var("AWS_ACCESS_KEY_ID"),
    }
    match prev_secret_key {
        Some(v) => std::env::set_var("AWS_SECRET_ACCESS_KEY", v),
        None => std::env::remove_var("AWS_SECRET_ACCESS_KEY"),
    }

    let err = result.err().expect(
        "an s3 blob backend with no AWS credentials must fail boot through the real \
             single-backend path -- a silent fs fallback would return Ok here instead",
    );
    let msg = err.to_string();
    assert!(
        msg.contains("AWS_ACCESS_KEY_ID"),
        "expected the credential-env error surfaced through build_server, got: {msg}"
    );
}

#[cfg(feature = "blob-s3")]
#[tokio::test]
#[serial]
#[serial_test::serial(config_ledger)]
async fn multi_backend_boot_wires_configured_s3_blob_store() {
    let prev_access_key = std::env::var("AWS_ACCESS_KEY_ID").ok();
    let prev_secret_key = std::env::var("AWS_SECRET_ACCESS_KEY").ok();
    std::env::remove_var("AWS_ACCESS_KEY_ID");
    std::env::remove_var("AWS_SECRET_ACCESS_KEY");

    let khive_cfg = KhiveConfig {
        backends: vec![BackendConfig {
            name: "main".to_string(),
            kind: BackendKind::Memory,
            path: None,
            cache_mb: None,
            journal_mode: None,
            wal_ceiling_bytes: None,
            disk_reserve_bytes: None,
            disk_guard_deadline_ms: None,
            served_kinds: None,
            read_only: false,
        }],
        storage: StorageSectionConfig {
            blob: Some(BlobConfig::S3 {
                bucket: "khive-blobs".to_string(),
                region: "us-east-1".to_string(),
                endpoint: None,
                prefix: None,
                allow_http: None,
            }),
        },
        ..KhiveConfig::default()
    };
    let base_cfg = base_runtime_config_for_multi_backend();

    let result = build_registry_for_multi_backend(base_cfg, &khive_cfg, None).await;

    match prev_access_key {
        Some(v) => std::env::set_var("AWS_ACCESS_KEY_ID", v),
        None => std::env::remove_var("AWS_ACCESS_KEY_ID"),
    }
    match prev_secret_key {
        Some(v) => std::env::set_var("AWS_SECRET_ACCESS_KEY", v),
        None => std::env::remove_var("AWS_SECRET_ACCESS_KEY"),
    }

    let err = result.err().expect(
        "an s3 blob backend with no AWS credentials must fail boot through the real \
             multi-backend path -- a silent fs fallback would return Ok here instead",
    );
    let msg = err.to_string();
    assert!(
        msg.contains("AWS_ACCESS_KEY_ID"),
        "expected the credential-env error surfaced through \
             build_registry_for_multi_backend, got: {msg}"
    );
}

// ── ADR-111 Amendment 2: the two tests above only
// prove the fail-closed error path. The three tests below exercise the
// successful construction-and-install branch of `install_resolved_blob_store`
// (the real call site: `:1826` single-backend, `:1567` multi-backend) plus
// the no-`[storage.blob]` filesystem-default boot promised by ADR-111
// Amendment 2. `BlobStore` carries a `Debug` supertrait (khive-storage)
// for exactly this purpose: it lets these tests tell which concrete
// backend got installed behind `Arc<dyn BlobStore>` via
// `format!("{store:?}")` without adding a downcast/type-name method to
// the production trait surface.

/// Isolated dummy (non-secret, never-valid) AWS credentials for the
/// success-path tests below. `S3BlobStore::new` only builds an
/// `AmazonS3` client (`object_store`'s `AmazonS3Builder::build`); it
/// performs no network I/O, so a syntactically-valid dummy key pair is
/// enough to reach a successful `Ok` construction.
#[cfg(feature = "blob-s3")]
const DUMMY_AWS_ACCESS_KEY_ID: &str = "AKIADUMMYWITNESSKEY00";
#[cfg(feature = "blob-s3")]
const DUMMY_AWS_SECRET_ACCESS_KEY: &str = "dummy-witness-secret-access-key-never-real";

/// RAII guard: sets the two AWS credential env vars to isolated dummy
/// values for the duration of the test, restoring whatever was
/// previously present (usually nothing) on drop. Paired with `#[serial]`
/// on every test that uses it, matching the convention the two boot
/// tests above already established for this same pair of env vars.
#[cfg(feature = "blob-s3")]
struct DummyAwsCredsGuard {
    prev_access_key: Option<String>,
    prev_secret_key: Option<String>,
}

#[cfg(feature = "blob-s3")]
impl DummyAwsCredsGuard {
    fn set() -> Self {
        let prev_access_key = std::env::var("AWS_ACCESS_KEY_ID").ok();
        let prev_secret_key = std::env::var("AWS_SECRET_ACCESS_KEY").ok();
        std::env::set_var("AWS_ACCESS_KEY_ID", DUMMY_AWS_ACCESS_KEY_ID);
        std::env::set_var("AWS_SECRET_ACCESS_KEY", DUMMY_AWS_SECRET_ACCESS_KEY);
        Self {
            prev_access_key,
            prev_secret_key,
        }
    }
}

#[cfg(feature = "blob-s3")]
impl Drop for DummyAwsCredsGuard {
    fn drop(&mut self) {
        match self.prev_access_key.take() {
            Some(v) => std::env::set_var("AWS_ACCESS_KEY_ID", v),
            None => std::env::remove_var("AWS_ACCESS_KEY_ID"),
        }
        match self.prev_secret_key.take() {
            Some(v) => std::env::set_var("AWS_SECRET_ACCESS_KEY", v),
            None => std::env::remove_var("AWS_SECRET_ACCESS_KEY"),
        }
    }
}

/// RAII guard: clears the `KHIVE_*` variables that would otherwise
/// override the temp `khive.toml` the boot tests write, restoring each
/// prior value (or absence) on drop, even on panic/unwind. `#[serial]`
/// serializes access but does not restore process-global state; this
/// guard does.
struct ClearedKhiveEnvGuard {
    prev: Vec<(&'static str, Option<std::ffi::OsString>)>,
}

impl ClearedKhiveEnvGuard {
    const VARS: [&'static str; 5] = [
        "KHIVE_DB",
        "KHIVE_ACTOR",
        "KHIVE_PACKS",
        "KHIVE_REQUIRE_ATTRIBUTED_ACTOR",
        "KHIVE_BLOB_ROOT",
    ];

    fn clear() -> Self {
        let prev = Self::VARS
            .iter()
            .map(|name| {
                let value = std::env::var_os(name);
                std::env::remove_var(name);
                (*name, value)
            })
            .collect();
        Self { prev }
    }
}

impl Drop for ClearedKhiveEnvGuard {
    fn drop(&mut self) {
        for (name, value) in self.prev.drain(..) {
            match value {
                Some(v) => std::env::set_var(name, v),
                None => std::env::remove_var(name),
            }
        }
    }
}

#[cfg(feature = "blob-s3")]
fn s3_blob_config() -> BlobConfig {
    BlobConfig::S3 {
        bucket: "khive-blobs".to_string(),
        region: "us-east-1".to_string(),
        endpoint: None,
        prefix: None,
        allow_http: None,
    }
}

/// Positive counterpart to `single_backend_boot_wires_configured_s3_blob_store`:
/// with valid (dummy) AWS credentials present, the single-backend startup
/// path's `install_resolved_blob_store` call (`:1826`) must actually
/// install an `S3BlobStore`, not merely fail closed when credentials are
/// absent. Round-4 remediation: drives the real `build_server` boot entry
/// (not `KhiveRuntime::new` + a direct `install_resolved_blob_store` call)
/// via a temporary `khive.toml` + parsed `Args`, selecting the `schedule`
/// pack so its already-installed runtime (`:1847`) is returned for
/// inspection.
#[cfg(feature = "blob-s3")]
#[tokio::test]
#[serial]
#[serial_test::serial(config_ledger)]
async fn single_backend_boot_installs_s3_blob_store_on_successful_selection() {
    let _env = ClearedKhiveEnvGuard::clear();
    let _creds = DummyAwsCredsGuard::set();

    let dir = tempfile::tempdir().expect("temp dir");
    let config_path = write_config(
        dir.path(),
        r#"
[storage.blob]
backend = "s3"
bucket = "khive-blobs"
region = "us-east-1"
"#,
    );

    use clap::Parser;
    let args = Args::parse_from([
        "mcp",
        "--db",
        ":memory:",
        "--pack",
        "kg",
        "--pack",
        "schedule",
        "--config",
        config_path.to_str().expect("utf8 path"),
    ]);

    let (_server, schedule_rt) = build_server(&args).await.expect(
        "valid dummy AWS credentials must resolve and install an S3BlobStore through the \
             real single-backend boot path",
    );
    let runtime = schedule_rt
        .expect("the schedule pack was selected so its installed runtime must be returned");

    let installed = runtime.blob_store().expect(
        "install_resolved_blob_store must call KhiveRuntime::install_blob_store at the \
             real :1826 call site",
    );
    let debug = format!("{installed:?}");
    assert!(
        debug.contains("S3BlobStore"),
        "expected the installed store to be an S3BlobStore, got: {debug}"
    );
}

/// A read-only runtime resolving an EXISTING blob root must be able to
/// install it for bounded reads: the boot helper's hydrator carries its
/// mode from construction, so the runtime's read-only install seam
/// accepts it, serves reads, and refuses mutation. Without the
/// mode-aware construction, the install refuses the hydrator the boot
/// just resolved and a read-only snapshot cannot serve blobs at all.
#[tokio::test]
#[serial]
async fn install_resolved_blob_store_read_only_runtime_gets_bounded_reads() {
    let _env = ClearedKhiveEnvGuard::clear();
    use khive_storage::BlobStore as _;
    let dir = tempfile::tempdir().expect("temp dir");
    let main_path = dir.path().join("snapshot.db");
    prepare_current_snapshot_source(&main_path);

    // Seed an existing root while writable; the read-only boot below
    // must open it without creating anything.
    let blob_root = dir.path().join("blobs");
    let seeded = {
        let seed_store =
            khive_db::stores::blob::FsBlobStore::new(blob_root.clone(), 0).expect("seed store");
        seed_store.put(b"seed".to_vec()).await.expect("seed put")
    };

    let khive_cfg = KhiveConfig {
        storage: StorageSectionConfig {
            blob: Some(BlobConfig::Fs {
                root: Some(blob_root.display().to_string()),
                floor_bytes: Some(0),
            }),
        },
        ..KhiveConfig::default()
    };
    let backend =
        Arc::new(StorageBackend::sqlite_read_only(&main_path).expect("read-only backend"));
    assert!(backend.is_read_only());
    let runtime = khive_runtime::KhiveRuntime::from_backend(
        Arc::clone(&backend),
        base_runtime_config_for_multi_backend(),
    );
    assert!(runtime.is_read_only());

    let _hydrator = install_resolved_blob_store(&runtime, &khive_cfg, backend.as_ref())
        .expect("a read-only runtime must install its resolved existing root")
        .expect("the configured root resolves to a store");

    let installed = runtime.blob_store().expect("installed store");
    assert!(
        installed.exists(&seeded).await.expect("exists"),
        "bounded reads must be served from the existing root"
    );
    let err = installed
        .put(b"post".to_vec())
        .await
        .expect_err("mutation must refuse on the read-only snapshot");
    assert!(err.to_string().contains("read-only"), "{err}");
}

/// Positive counterpart to `multi_backend_boot_wires_configured_s3_blob_store`:
/// with valid (dummy) AWS credentials present, the multi-backend startup
/// path must resolve the configured `S3BlobStore` once (`:1567`) and
/// install it on every per-pack runtime this boot produces.
#[cfg(feature = "blob-s3")]
#[tokio::test]
#[serial]
#[serial_test::serial(config_ledger)]
async fn multi_backend_boot_installs_s3_blob_store_on_successful_selection() {
    let _creds = DummyAwsCredsGuard::set();

    let khive_cfg = KhiveConfig {
        backends: vec![BackendConfig {
            name: "main".to_string(),
            kind: BackendKind::Memory,
            path: None,
            cache_mb: None,
            journal_mode: None,
            wal_ceiling_bytes: None,
            disk_reserve_bytes: None,
            disk_guard_deadline_ms: None,
            served_kinds: None,
            read_only: false,
        }],
        storage: StorageSectionConfig {
            blob: Some(s3_blob_config()),
        },
        ..KhiveConfig::default()
    };
    let base_cfg = base_runtime_config_for_multi_backend();

    let multi = build_registry_for_multi_backend(base_cfg, &khive_cfg, None)
        .await
        .expect("valid dummy AWS credentials must resolve through the multi-backend path");

    assert!(
        !multi.per_pack_runtimes.is_empty(),
        "precondition: the base config declares at least one pack"
    );
    for (pack_name, rt) in &multi.per_pack_runtimes {
        let store = rt.blob_store().unwrap_or_else(|| {
            panic!("pack {pack_name:?} must have the S3 selection installed on its runtime")
        });
        let debug = format!("{store:?}");
        assert!(
            debug.contains("S3BlobStore"),
            "pack {pack_name:?}: expected the installed store to be an S3BlobStore, got: {debug}"
        );
    }
}

// Requires the "moodboard" pack name to be registered, which only
// happens when the optional khive-pack-moodboard crate is linked in.
#[cfg(feature = "pack-moodboard")]
#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn multi_backend_boot_shares_one_hydrator_across_default_core_blob_and_moodboard() {
    let blob_root = tempfile::tempdir().expect("blob root");
    let khive_cfg = KhiveConfig {
        backends: vec![BackendConfig {
            name: "main".to_string(),
            kind: BackendKind::Memory,
            path: None,
            cache_mb: None,
            journal_mode: None,
            wal_ceiling_bytes: None,
            disk_reserve_bytes: None,
            disk_guard_deadline_ms: None,
            served_kinds: None,
            read_only: false,
        }],
        storage: StorageSectionConfig {
            blob: Some(BlobConfig::Fs {
                root: Some(blob_root.path().to_string_lossy().into_owned()),
                floor_bytes: Some(0),
            }),
        },
        ..KhiveConfig::default()
    };
    let mut base_cfg = base_runtime_config_for_multi_backend();
    base_cfg.packs = vec!["kg".into(), "blob".into(), "moodboard".into()];
    base_cfg.blob_hydration_bytes = khive_storage::MAX_BLOB_WHOLE_BYTES;

    let multi = build_registry_for_multi_backend(base_cfg, &khive_cfg, None)
        .await
        .expect("multi-backend registry build");
    let expected = multi
        .default_runtime
        .blob_hydrator()
        .expect("default runtime hydrator");
    assert_eq!(expected.budget_bytes(), khive_storage::MAX_BLOB_WHOLE_BYTES);

    for pack_name in ["kg", "blob", "moodboard"] {
        let runtime = multi
            .per_pack_runtimes
            .get(pack_name)
            .unwrap_or_else(|| panic!("missing {pack_name} runtime"));
        let installed = runtime
            .blob_hydrator()
            .unwrap_or_else(|| panic!("missing {pack_name} hydrator"));
        assert!(
            Arc::ptr_eq(&installed, &expected),
            "{pack_name} must share the default runtime's aggregate budget"
        );
        let core = runtime.core().blob_hydrator().expect("core hydrator");
        assert!(
            Arc::ptr_eq(&core, &expected),
            "{pack_name}.core() must share the same aggregate budget"
        );
    }

    let blob_runtime = multi.per_pack_runtimes.get("blob").expect("blob runtime");
    let moodboard_runtime = multi
        .per_pack_runtimes
        .get("moodboard")
        .expect("moodboard runtime");
    let content_ref = blob_runtime
        .blob_store()
        .expect("raw store")
        .put(vec![b'x'])
        .await
        .expect("publish contention fixture");

    let held = blob_runtime
        .core()
        .blob_hydrator()
        .expect("blob core hydrator")
        .hydrate_verified(&content_ref, khive_storage::MAX_BLOB_WHOLE_BYTES)
        .await
        .expect("reserve the full shared budget");

    let contender_hydrator = moodboard_runtime
        .blob_hydrator()
        .expect("moodboard hydrator");
    let contender_ref = content_ref.clone();
    let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
    let mut contender = tokio::spawn(async move {
        let _ = entered_tx.send(());
        contender_hydrator.hydrate_verified(&contender_ref, 1).await
    });
    entered_rx.await.expect("contender entered task");
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(25), &mut contender)
            .await
            .is_err(),
        "moodboard hydration must wait while blob/core holds the shared budget"
    );

    drop(held);
    let contender_blob = tokio::time::timeout(std::time::Duration::from_secs(1), contender)
        .await
        .expect("contender should wake when the shared lease drops")
        .expect("contender task")
        .expect("contender hydration");
    assert_eq!(contender_blob.bytes(), b"x");
}

/// Guards the ADR-111 Amendment 2 fs-default promise (`docs/adr/ADR-111-blob-store.md:538-541`):
/// with no `[storage.blob]` section at all, the single-backend startup
/// path must still install a usable `FsBlobStore` rooted beside the
/// database file, and that store must actually round-trip a blob --
/// not merely construct without error. Round-4 remediation: drives the
/// real `build_server` boot entry via a temporary (sectionless)
/// `khive.toml` + parsed `Args`, selecting the `schedule` pack so its
/// already-installed runtime (`:1847`) is returned for inspection.
#[tokio::test]
#[serial]
#[serial_test::serial(config_ledger)]
async fn single_backend_boot_default_fs_blob_store_is_usable_without_storage_section() {
    let _env = ClearedKhiveEnvGuard::clear();

    let dir = tempfile::tempdir().expect("temp dir");
    let db_path = dir.path().join("main.db");
    let config_path = write_config(dir.path(), "");

    use clap::Parser;
    let args = Args::parse_from([
        "mcp",
        "--db",
        db_path.to_str().expect("utf8 path"),
        "--pack",
        "kg",
        "--pack",
        "schedule",
        "--config",
        config_path.to_str().expect("utf8 path"),
    ]);

    let (_server, schedule_rt) = build_server(&args)
            .await
            .expect("absent [storage.blob] must resolve the fs default through the real single-backend boot path");
    let runtime = schedule_rt
        .expect("the schedule pack was selected so its installed runtime must be returned");

    let installed = runtime.blob_store().expect(
        "install_resolved_blob_store must call KhiveRuntime::install_blob_store at the \
             real :1826 call site for a file-backed backend",
    );
    let debug = format!("{installed:?}");
    assert!(
        debug.contains("FsBlobStore"),
        "expected the default store to be an FsBlobStore, got: {debug}"
    );

    // The absent-section default keeps FsBlobStore's 100 GB free-space
    // floor — that default is exactly what this test locks in, and a CI
    // runner legitimately may not clear it. A CapacityFloor rejection can
    // only come from inside FsBlobStore::put, so it is equally valid
    // proof that the boot path wired a live fs-default store; round-trip
    // only when the volume has room.
    match installed
        .put(b"adr-111 fs-default regression".to_vec())
        .await
    {
        Ok(content_ref) => {
            let round_tripped = installed
                .get_bounded_verified(&content_ref, khive_storage::MAX_BLOB_WHOLE_BYTES)
                .await
                .expect("fs-default store must serve back what it just accepted");
            assert_eq!(
                round_tripped, b"adr-111 fs-default regression",
                "fs-default store must round-trip the exact bytes written"
            );
        }
        Err(khive_storage::StorageError::CapacityFloor { .. }) => {}
        Err(other) => panic!("fs-default store must accept a write: {other:?}"),
    }
}

fn prepare_current_snapshot_source(path: &std::path::Path) {
    let backend = StorageBackend::sqlite_for_test(path).expect("create snapshot source");
    backend
        .prepare_core_schema()
        .expect("prepare exact-current migration ledger");
    drop(backend);
    let gc_lock = std::path::PathBuf::from(format!(
        "{}.khive-blob-gc.lock",
        path.as_os_str().to_string_lossy()
    ));
    if gc_lock.exists() {
        std::fs::remove_file(&gc_lock)
            .expect("snapshot fixture must start without a writable GC-lock sidecar");
    }
    #[cfg(unix)]
    freeze_snapshot_sidecars(path);
}

fn blob_only_runtime_config() -> RuntimeConfig {
    RuntimeConfig {
        packs: vec!["blob".to_string()],
        ..base_runtime_config_for_multi_backend()
    }
}

/// Schema administration does not construct a serving runtime. Once the
/// attachment cutover is already complete, an otherwise-valid read-only
/// snapshot therefore must not need (or materialize) its configured blob
/// backend merely to report a no-op migration.
#[tokio::test]
#[serial]
async fn exact_current_read_only_schema_admin_skips_unused_blob_resolution() {
    let _env = ClearedKhiveEnvGuard::clear();
    let dir = tempfile::tempdir().expect("temp dir");
    let main_path = dir.path().join("snapshot.db");
    let missing_blob_root = dir.path().join("must-not-be-created");
    let gc_lock = std::path::PathBuf::from(format!(
        "{}.khive-blob-gc.lock",
        main_path.as_os_str().to_string_lossy()
    ));
    prepare_current_snapshot_source(&main_path);
    let before = std::fs::read(&main_path).expect("read exact-current snapshot");

    let khive_cfg = KhiveConfig {
        backends: vec![BackendConfig {
            name: BackendId::MAIN.to_string(),
            kind: BackendKind::Sqlite,
            path: Some(main_path.clone()),
            cache_mb: None,
            journal_mode: None,
            wal_ceiling_bytes: None,
            disk_reserve_bytes: None,
            disk_guard_deadline_ms: None,
            served_kinds: None,
            read_only: true,
        }],
        storage: StorageSectionConfig {
            blob: Some(BlobConfig::Fs {
                root: Some(missing_blob_root.display().to_string()),
                floor_bytes: Some(0),
            }),
        },
        ..KhiveConfig::default()
    };

    let statuses = migrate_configured_storage_topology(
        base_runtime_config_for_multi_backend(),
        &khive_cfg,
        None,
        Some(BackendId::MAIN),
    )
    .await
    .expect("an exact-current admin migration must not resolve unused blob storage");

    assert_eq!(statuses.len(), 1);
    assert_eq!(statuses[0].backend, BackendId::MAIN);
    assert_eq!(
        statuses[0].applied_version,
        khive_db::MIGRATIONS
            .last()
            .expect("migration ledger")
            .version
    );
    assert_eq!(
        std::fs::read(&main_path).expect("re-read exact-current snapshot"),
        before,
        "a no-op read-only migration must preserve database bytes"
    );
    assert!(
        !missing_blob_root.exists(),
        "schema administration must not materialize an unused blob root"
    );
    assert!(
        !gc_lock.exists(),
        "an exact-current no-op must not acquire write-side GC ownership"
    );
}

/// The default fs root is optional when no `[storage.blob]` section was
/// declared. A snapshot boot must not create that directory merely by
/// installing the blob pack, and `blob.put` must report the pack runtime's
/// read-only mode before attempting any physical store write.
#[tokio::test]
#[serial]
#[serial_test::serial(config_ledger)]
async fn read_only_single_backend_neither_creates_blob_root_nor_accepts_blob_put() {
    let _env = ClearedKhiveEnvGuard::clear();
    let dir = tempfile::tempdir().unwrap();
    let main_path = dir.path().join("snapshot.db");
    let blob_root = dir.path().join("blobs");
    prepare_current_snapshot_source(&main_path);

    let khive_cfg = KhiveConfig {
        backends: vec![BackendConfig {
            name: BackendId::MAIN.to_string(),
            kind: BackendKind::Sqlite,
            path: Some(main_path),
            cache_mb: None,
            journal_mode: None,
            wal_ceiling_bytes: None,
            disk_reserve_bytes: None,
            disk_guard_deadline_ms: None,
            served_kinds: None,
            read_only: true,
        }],
        ..KhiveConfig::default()
    };
    let multi = build_registry_for_multi_backend(blob_only_runtime_config(), &khive_cfg, None)
        .await
        .expect("read-only blob-pack registry must boot without creating a store");
    assert!(
        !blob_root.exists(),
        "snapshot boot must not materialize the default FsBlobStore root"
    );

    let error = multi
        .registry
        .dispatch("blob.put", serde_json::json!({"bytes": "YQ=="}))
        .await
        .expect_err("blob.put must reject on its read-only pack runtime");
    assert!(error.to_string().contains("read-only"), "{error}");
    assert!(
        !blob_root.exists(),
        "the rejected put must remain side-effect free"
    );
}

/// Mixed topology is governed by the runtime assigned to the blob pack,
/// not by the main audit backend. A writable main must not accidentally
/// make a read-only blob secondary writable or create its default fs root.
#[tokio::test]
#[serial]
#[serial_test::serial(config_ledger)]
async fn read_only_blob_secondary_refuses_put_beside_writable_main() {
    use khive_runtime::PackConfig;

    let _env = ClearedKhiveEnvGuard::clear();
    let dir = tempfile::tempdir().unwrap();
    let main_path = dir.path().join("main.db");
    let archive_path = dir.path().join("blob-snapshot.db");
    let archive_gc_lock = {
        let mut path = archive_path.as_os_str().to_os_string();
        path.push(".khive-blob-gc.lock");
        std::path::PathBuf::from(path)
    };
    let blob_root = dir.path().join("blobs");
    prepare_current_snapshot_source(&main_path);
    prepare_current_snapshot_source(&archive_path);
    assert!(!archive_gc_lock.exists());

    let khive_cfg = KhiveConfig {
        backends: vec![
            BackendConfig {
                name: BackendId::MAIN.to_string(),
                kind: BackendKind::Sqlite,
                path: Some(main_path),
                cache_mb: None,
                journal_mode: None,
                wal_ceiling_bytes: None,
                disk_reserve_bytes: None,
                disk_guard_deadline_ms: None,
                served_kinds: None,
                read_only: false,
            },
            BackendConfig {
                name: "blob-snapshot".to_string(),
                kind: BackendKind::Sqlite,
                path: Some(archive_path),
                cache_mb: None,
                journal_mode: None,
                wal_ceiling_bytes: None,
                disk_reserve_bytes: None,
                disk_guard_deadline_ms: None,
                served_kinds: None,
                read_only: true,
            },
        ],
        packs: HashMap::from([(
            "blob".to_string(),
            PackConfig {
                backend: "blob-snapshot".to_string(),
                verbs_disabled: Vec::new(),
                no_embed: false,
            },
        )]),
        ..KhiveConfig::default()
    };
    let multi = build_registry_for_multi_backend(blob_only_runtime_config(), &khive_cfg, None)
        .await
        .expect("mixed topology must boot");
    let error = multi
        .registry
        .dispatch("blob.put", serde_json::json!({"bytes": "YQ=="}))
        .await
        .expect_err("read-only blob secondary must reject put");
    assert!(error.to_string().contains("read-only"), "{error}");
    assert!(
        !blob_root.exists(),
        "main writability must not create storage for a read-only blob pack"
    );
    assert!(
            !archive_gc_lock.exists(),
            "an exact-current read-only secondary must be inventoried without acquiring a write-side GC lock file"
        );
}

/// Positive mixed-topology counterpart: a read-only main does not disable
/// a blob pack explicitly routed to a writable secondary.
#[tokio::test]
#[serial]
#[serial_test::serial(config_ledger)]
async fn writable_blob_secondary_accepts_put_beside_read_only_main() {
    use khive_runtime::PackConfig;

    let _env = ClearedKhiveEnvGuard::clear();
    let dir = tempfile::tempdir().unwrap();
    let main_path = dir.path().join("main-snapshot.db");
    let blob_db = dir.path().join("blob-writable.db");
    let blob_root = dir.path().join("writable-blobs");
    prepare_current_snapshot_source(&main_path);
    prepare_current_snapshot_source(&blob_db);

    let khive_cfg = KhiveConfig {
        backends: vec![
            BackendConfig {
                name: BackendId::MAIN.to_string(),
                kind: BackendKind::Sqlite,
                path: Some(main_path),
                cache_mb: None,
                journal_mode: None,
                wal_ceiling_bytes: None,
                disk_reserve_bytes: None,
                disk_guard_deadline_ms: None,
                served_kinds: None,
                read_only: true,
            },
            BackendConfig {
                name: "blob-writable".to_string(),
                kind: BackendKind::Sqlite,
                path: Some(blob_db),
                cache_mb: None,
                journal_mode: None,
                wal_ceiling_bytes: None,
                disk_reserve_bytes: None,
                disk_guard_deadline_ms: None,
                served_kinds: None,
                read_only: false,
            },
        ],
        packs: HashMap::from([(
            "blob".to_string(),
            PackConfig {
                backend: "blob-writable".to_string(),
                verbs_disabled: Vec::new(),
                no_embed: false,
            },
        )]),
        storage: StorageSectionConfig {
            blob: Some(BlobConfig::Fs {
                root: Some(blob_root.display().to_string()),
                floor_bytes: Some(0),
            }),
        },
        ..KhiveConfig::default()
    };
    let multi = build_registry_for_multi_backend(blob_only_runtime_config(), &khive_cfg, None)
        .await
        .expect("writable blob secondary must boot beside read-only main");
    let result = multi
        .registry
        .dispatch("blob.put", serde_json::json!({"bytes": "YQ=="}))
        .await;
    assert!(
        result.is_ok(),
        "writable blob secondary must accept put: {result:?}"
    );
    assert!(
        blob_root.exists(),
        "writable blob storage may materialize its root"
    );
}

/// Regression for ADR-073: a pack assigned to a secondary backend must
/// have `core_backend` wired at boot so that `rt.core().backend_id()` returns "main".
///
/// Before the fix, `build_server_multi_backend` called `KhiveRuntime::from_backend`
/// directly (without `with_core_backend`), so `core()` fell back to `self.clone()` and
/// returned the secondary-backend handle — silently defeating the ADR-073 contract.
/// Both boot paths now delegate to `build_pack_runtime`, which applies the wiring in
/// one place and prevents any future path from drifting.
#[tokio::test]
#[serial]
#[serial_test::serial(config_ledger)]
async fn secondary_pack_runtime_core_resolves_to_main_after_build_registry() {
    use khive_runtime::PackConfig;

    let khive_cfg = KhiveConfig {
        backends: vec![
            BackendConfig {
                name: "main".to_string(),
                kind: BackendKind::Memory,
                path: None,
                cache_mb: None,
                journal_mode: None,
                wal_ceiling_bytes: None,
                disk_reserve_bytes: None,
                disk_guard_deadline_ms: None,
                served_kinds: None,
                read_only: false,
            },
            BackendConfig {
                name: "secondary".to_string(),
                kind: BackendKind::Memory,
                path: None,
                cache_mb: None,
                journal_mode: None,
                wal_ceiling_bytes: None,
                disk_reserve_bytes: None,
                disk_guard_deadline_ms: None,
                served_kinds: None,
                read_only: false,
            },
        ],
        packs: {
            let mut m = std::collections::HashMap::new();
            m.insert(
                "comm".to_string(),
                PackConfig {
                    backend: "secondary".to_string(),
                    verbs_disabled: Vec::new(),
                    no_embed: false,
                },
            );
            m
        },
        ..KhiveConfig::default()
    };

    let base_cfg = base_runtime_config_for_multi_backend();

    let result = build_registry_for_multi_backend(base_cfg, &khive_cfg, None)
        .await
        .expect("multi-backend registry must boot");

    let comm_rt = result
        .per_pack_runtimes
        .get("comm")
        .expect("comm pack runtime must be present in per_pack_runtimes");

    // Own backend_id is "secondary" — not main.
    assert_eq!(
        comm_rt.backend_id().as_str(),
        "secondary",
        "comm pack runtime's own backend_id must be \"secondary\""
    );

    // ADR-073 contract: core() on a secondary-backend pack must return a
    // main-bound handle, not a clone of self. Failure here means the
    // build_pack_runtime wiring was not applied.
    assert_eq!(
        comm_rt.core().backend_id().as_str(),
        BackendId::MAIN,
        "secondary-backend pack must have core_backend wired to main (ADR-073); \
             core().backend_id() returned {:?} — build_pack_runtime wiring missing",
        comm_rt.core().backend_id().as_str()
    );
}

/// ADR-091 Amendment 3 fan-out regression: two backends declared at
/// alias spellings of the SAME database file (a direct path and a
/// symlinked path) must mint the same canonical `DbIdentity` and
/// therefore dedup to exactly one secondary pool. The pointer-identity
/// dedup this replaced would have kept both `Arc<ConnectionPool>`
/// instances distinct, letting two `SweepBackend`s race on one
/// heartbeat file.
#[tokio::test]
#[serial]
#[cfg(unix)]
#[serial_test::serial(config_ledger)]
async fn secondary_pools_dedup_by_canonical_identity_across_alias_spellings() {
    use khive_runtime::PackConfig;

    let dir = tempfile::tempdir().unwrap();
    let real_path = dir.path().join("khive.db");
    std::fs::write(&real_path, b"").unwrap();
    let alias_path = dir.path().join("khive_alias.db");
    std::os::unix::fs::symlink(&real_path, &alias_path).unwrap();

    let khive_cfg = KhiveConfig {
        backends: vec![
            BackendConfig {
                name: "main".to_string(),
                kind: BackendKind::Memory,
                path: None,
                cache_mb: None,
                journal_mode: None,
                wal_ceiling_bytes: None,
                disk_reserve_bytes: None,
                disk_guard_deadline_ms: None,
                served_kinds: None,
                read_only: false,
            },
            BackendConfig {
                name: "direct".to_string(),
                kind: BackendKind::Sqlite,
                path: Some(real_path.clone()),
                cache_mb: None,
                journal_mode: None,
                wal_ceiling_bytes: None,
                disk_reserve_bytes: None,
                disk_guard_deadline_ms: None,
                served_kinds: None,
                read_only: false,
            },
            BackendConfig {
                name: "alias".to_string(),
                kind: BackendKind::Sqlite,
                path: Some(alias_path.clone()),
                cache_mb: None,
                journal_mode: None,
                wal_ceiling_bytes: None,
                disk_reserve_bytes: None,
                disk_guard_deadline_ms: None,
                served_kinds: None,
                read_only: false,
            },
        ],
        packs: {
            let mut m = std::collections::HashMap::new();
            m.insert(
                "kg".to_string(),
                PackConfig {
                    backend: "direct".to_string(),
                    verbs_disabled: Vec::new(),
                    no_embed: false,
                },
            );
            m.insert(
                "comm".to_string(),
                PackConfig {
                    backend: "alias".to_string(),
                    verbs_disabled: Vec::new(),
                    no_embed: false,
                },
            );
            m
        },
        ..KhiveConfig::default()
    };

    let base_cfg = base_runtime_config_for_multi_backend();
    let multi = build_registry_for_multi_backend(base_cfg, &khive_cfg, None)
        .await
        .expect("multi-backend registry with alias-spelled backends must boot");

    let secondary = secondary_file_backed_pools(&multi);
    assert_eq!(
        secondary.len(),
        1,
        "two backends aliasing the same database file must dedup to exactly one \
             secondary pool by canonical identity, got {} pools",
        secondary.len()
    );

    let server = build_server_from_multi_backend_registry(multi, &khive_cfg, None);
    let mut backends = Vec::new();
    if let Some(pool) = server.pool() {
        backends.push(khive_db::SweepBackend {
            pool,
            is_main: true,
        });
    }
    for pool in server.secondary_pools() {
        backends.push(khive_db::SweepBackend {
            pool,
            is_main: false,
        });
    }
    assert_eq!(
        backends.len(),
        1,
        "exactly one SweepBackend must survive dedup for the alias pair — the \
             in-memory main backend contributes no pool of its own"
    );
}

/// Issue #553: `--db :memory:` (or `KHIVE_DB=:memory:`) must not be silently
/// ignored just because `[[backends]]` declares real sqlite backends. Passing
/// `Some(":memory:")` as `cli_db_override` must force every declared backend
/// in-memory for this invocation, and the declared sqlite paths must never be
/// created on disk.
#[tokio::test]
#[serial]
#[serial_test::serial(config_ledger)]
async fn memory_override_forces_all_backends_in_memory_and_never_creates_sqlite_file() {
    use khive_runtime::PackConfig;

    let dir = tempfile::tempdir().unwrap();
    let main_path = dir.path().join("main_should_never_be_created.db");
    let secondary_path = dir.path().join("secondary_should_never_be_created.db");

    let khive_cfg = KhiveConfig {
        backends: vec![
            BackendConfig {
                name: "main".to_string(),
                kind: BackendKind::Sqlite,
                path: Some(main_path.clone()),
                cache_mb: None,
                journal_mode: None,
                wal_ceiling_bytes: None,
                disk_reserve_bytes: None,
                disk_guard_deadline_ms: None,
                served_kinds: None,
                read_only: false,
            },
            BackendConfig {
                name: "secondary".to_string(),
                kind: BackendKind::Sqlite,
                path: Some(secondary_path.clone()),
                cache_mb: None,
                journal_mode: None,
                wal_ceiling_bytes: None,
                disk_reserve_bytes: None,
                disk_guard_deadline_ms: None,
                served_kinds: None,
                read_only: false,
            },
        ],
        packs: {
            let mut m = std::collections::HashMap::new();
            m.insert(
                "comm".to_string(),
                PackConfig {
                    backend: "secondary".to_string(),
                    verbs_disabled: Vec::new(),
                    no_embed: false,
                },
            );
            m
        },
        ..KhiveConfig::default()
    };

    let base_cfg = base_runtime_config_for_multi_backend();

    let result = build_registry_for_multi_backend(base_cfg, &khive_cfg, Some(":memory:")).await;
    if let Err(ref e) = result {
        panic!(
            "--db :memory: override must force both declared sqlite backends \
                 in-memory and boot successfully; got: {e}"
        );
    }

    assert!(
        !main_path.exists(),
        "main backend's declared sqlite path must never be created on disk when \
             --db :memory: overrides it; found file at {main_path:?}"
    );
    assert!(
        !secondary_path.exists(),
        "secondary backend's declared sqlite path must never be created on disk \
             when --db :memory: overrides it; found file at {secondary_path:?}"
    );
}

fn sqlite_multi_backend_config(main_path: PathBuf, secondary_path: PathBuf) -> KhiveConfig {
    use khive_runtime::PackConfig;

    KhiveConfig {
        backends: vec![
            BackendConfig {
                name: "main".to_string(),
                kind: BackendKind::Sqlite,
                path: Some(main_path),
                cache_mb: None,
                journal_mode: None,
                wal_ceiling_bytes: None,
                disk_reserve_bytes: None,
                disk_guard_deadline_ms: None,
                served_kinds: None,
                read_only: false,
            },
            BackendConfig {
                name: "secondary".to_string(),
                kind: BackendKind::Sqlite,
                path: Some(secondary_path),
                cache_mb: None,
                journal_mode: None,
                wal_ceiling_bytes: None,
                disk_reserve_bytes: None,
                disk_guard_deadline_ms: None,
                served_kinds: None,
                read_only: false,
            },
        ],
        packs: {
            let mut packs = std::collections::HashMap::new();
            packs.insert(
                "comm".to_string(),
                PackConfig {
                    backend: "secondary".to_string(),
                    verbs_disabled: Vec::new(),
                    no_embed: false,
                },
            );
            packs
        },
        ..KhiveConfig::default()
    }
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn multi_backend_boot_returns_error_for_incompatible_reduced_secondary_index() {
    let model = lattice_embed::EmbeddingModel::EmbeddingGemma2;
    let name = "embeddinggemma-2@256";
    for actual_width in [256, 768] {
        let temp = tempfile::tempdir().unwrap();
        let secondary = temp.path().join("secondary.db");
        {
            let backend = StorageBackend::sqlite_for_test(&secondary).unwrap();
            backend.prepare_core_schema().unwrap();
            backend
                .register_embedding_model(name, model.model_id(), model.key_version(), 256)
                .unwrap();
            backend
                .vectors("embeddinggemma_2_256", name, actual_width)
                .unwrap();
        }

        let config = sqlite_multi_backend_config(temp.path().join("main.db"), secondary);
        let mut base = base_runtime_config_for_multi_backend();
        base.volume_lock_dir = Some(temp.path().to_path_buf());
        base.engines = Some(vec![khive_runtime::EngineConfig {
            name: model.to_string(),
            dims: Some(256),
            weight: 1.0,
        }]);
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            build_server_multi_backend(base, &config, None),
        )
        .await
        .expect("multi-backend boot must complete");
        if actual_width == 256 {
            assert!(result.is_ok(), "compatible secondary must boot");
        } else {
            let error = result.err().expect("incompatible secondary must fail boot");
            let message = format!("{error:#}");
            for fragment in ["backend \"secondary\"", name, "incompatible dimensions"] {
                assert!(message.contains(fragment), "{message}");
            }
        }
    }
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
#[cfg(feature = "pack-code")]
async fn code_pack_runtime_receives_every_declared_sqlite_backend_path() {
    let temp = tempfile::tempdir().unwrap();
    let main_path = temp.path().join("main.db");
    let secondary_path = temp.path().join("secondary.db");
    let mut config = sqlite_multi_backend_config(main_path.clone(), secondary_path.clone());
    config.packs.clear();
    config.packs.insert(
        "code".to_string(),
        khive_runtime::PackConfig {
            backend: "secondary".to_string(),
            verbs_disabled: Vec::new(),
            no_embed: false,
        },
    );
    config.backends.push(BackendConfig {
        name: "volatile".to_string(),
        kind: BackendKind::Memory,
        path: None,
        cache_mb: None,
        journal_mode: None,
        wal_ceiling_bytes: None,
        disk_reserve_bytes: None,
        disk_guard_deadline_ms: None,
        served_kinds: None,
        read_only: false,
    });
    let mut base = base_runtime_config_for_multi_backend();
    base.packs = vec!["kg".into(), "code".into()];

    let multi = build_registry_for_multi_backend(base, &config, None)
        .await
        .expect("multi-backend code pack boots");
    let expected = [main_path, secondary_path];
    assert_eq!(
        multi.default_runtime.declared_backend_db_paths(),
        expected.as_slice()
    );
    assert_eq!(
        multi.per_pack_runtimes["code"].declared_backend_db_paths(),
        expected.as_slice()
    );
}

#[tokio::test]
#[serial]
#[serial_test::serial(config_ledger)]
async fn concrete_db_override_matching_declared_main_backend_path_is_accepted() {
    let dir = tempfile::tempdir().unwrap();
    let main_path = dir.path().join("main.db");
    let nested = dir.path().join("nested");
    std::fs::create_dir(&nested).unwrap();
    let declared_main_path = nested.join("..").join("main.db");
    assert_ne!(declared_main_path, main_path);
    let secondary_path = dir.path().join("secondary.db");
    let khive_cfg = sqlite_multi_backend_config(declared_main_path, secondary_path);
    let override_value = main_path.to_str().unwrap();
    let base_cfg = RuntimeConfig {
        db_path: khive_runtime::resolve_db_anchor(Some(override_value)),
        ..base_runtime_config_for_multi_backend()
    };

    let result = build_registry_for_multi_backend(base_cfg, &khive_cfg, Some(override_value)).await;

    if let Err(error) = result {
        panic!(
                "a concrete database override resolving to the declared main backend must be accepted: {error}"
            );
    }
}

#[test]
#[serial]
fn concrete_db_override_diverging_from_declared_main_backend_is_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let main_path = dir.path().join("main.db");
    let secondary_path = dir.path().join("secondary.db");
    let override_path = dir.path().join("override.db");
    let khive_cfg = sqlite_multi_backend_config(main_path, secondary_path);
    let override_value = override_path.to_str().unwrap();
    let config_path = dir.path().join("config.toml");

    let error = validate_db_override_against_backends_with_source(
        Some(override_value),
        &khive_cfg.backends,
        Some(&config_path),
    )
    .expect_err("a divergent concrete database override must remain ambiguous");

    assert!(error
        .to_string()
        .contains(&config_path.display().to_string()));
    let envelope = db_override_refusal_envelope(&error)
        .expect("database override conflict must carry a stable refusal envelope");
    assert_eq!(envelope["ok"], false);
    assert_eq!(envelope["invocation"]["started"], false);
    assert_eq!(envelope["error"]["code"], DB_OVERRIDE_CONFLICT_CODE);
    assert_eq!(envelope["error"]["db_override"], override_value);
    assert_eq!(envelope["error"]["declared_backends"], 2);
    assert_eq!(
        envelope["error"]["config_path"],
        config_path.display().to_string()
    );

    let msg = error.to_string();
    assert!(
        msg.contains("./khive.toml")
            && msg.contains("<db-dir>/config.toml")
            && msg.contains("~/.khive/config.toml"),
        "remedy must name every searched config filename; got: {msg}"
    );
    assert!(
        msg.contains("--config <file>") && msg.contains("KHIVE_CONFIG"),
        "remedy must name the --config/KHIVE_CONFIG escape; got: {msg}"
    );
    assert!(
            !msg.contains(":memory:"),
            "remedy must not recommend the discarding :memory: override for ingest-shaped work; got: {msg}"
        );
    assert!(
        !override_path.exists(),
        "rejecting an override must not create its database path"
    );
}

/// An intermediate error carrier (a `std::error::Error` whose `source()`
/// is the typed conflict) one level deep must still yield the refusal
/// envelope: the top-level `downcast_ref` sees only the carrier itself,
/// so the lookup walks the error's source chain.
#[test]
fn refusal_envelope_survives_one_level_of_error_wrapping() {
    /// One-level carrier: its `source()` IS the typed conflict.
    #[derive(Debug)]
    struct FrameCarrier(DatabaseOverrideConflict);

    impl std::fmt::Display for FrameCarrier {
        fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(formatter, "daemon spawn refused the frame")
        }
    }

    impl std::error::Error for FrameCarrier {
        fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
            Some(&self.0)
        }
    }

    let wrapped = anyhow::Error::from(FrameCarrier(DatabaseOverrideConflict::new(
        "/tmp/other.db",
        2,
        None,
    )));

    assert!(
        wrapped.downcast_ref::<DatabaseOverrideConflict>().is_none(),
        "precondition: the top-level downcast must NOT see through an intermediate carrier"
    );
    let envelope = db_override_refusal_envelope(&wrapped)
        .expect("the refusal envelope must survive a one-level error wrapper");
    assert_eq!(envelope["ok"], false);
    assert_eq!(envelope["invocation"]["started"], false);
    assert_eq!(envelope["error"]["code"], DB_OVERRIDE_CONFLICT_CODE);
    assert_eq!(envelope["error"]["db_override"], "/tmp/other.db");
    assert_eq!(envelope["error"]["declared_backends"], 2);
}

/// The conflict guard must not fire when no backends are declared at all:
/// there is nothing for a concrete override to collapse, and the
/// main-backend lookup finds nothing — without the helper's own
/// empty-backends guard, EVERY single-backend override would be
/// misclassified as ambiguous.
#[test]
fn reject_conflicting_db_override_accepts_any_concrete_override_with_no_backends() {
    reject_conflicting_db_override_with_source(Some("/tmp/single-backend-override.db"), &[], None)
        .expect("no declared backends means no possible conflict");
}

/// With no declared backends a concrete override names the database
/// directly, so normalization must PRESERVE the override-derived anchor
/// rather than collapsing it to the no-override anchor — the rewrite is
/// only proven sound against a declared `main` backend. Break the
/// `!backends.is_empty()` guard in
/// `normalize_redundant_db_override_with_source` and this test fails.
#[test]
fn normalize_preserves_concrete_override_with_no_backends() {
    let override_value = "/tmp/single-backend-override.db";
    let mut config = RuntimeConfig {
        db_path: khive_runtime::resolve_db_anchor(Some(override_value)),
        ..RuntimeConfig::default()
    };
    let anchor_before = config.db_path.clone();
    assert_ne!(
        anchor_before,
        khive_runtime::resolve_db_anchor(None),
        "fixture must start from an override-derived anchor distinct from the default"
    );

    let force_memory =
        normalize_redundant_db_override_with_source(&mut config, Some(override_value), &[], None)
            .expect("a concrete override with no declared backends must be accepted");

    assert!(!force_memory, "a concrete override never forces :memory:");
    assert_eq!(
        config.db_path, anchor_before,
        "override-derived anchor must survive normalization when no backends are declared"
    );
}

#[test]
fn declared_topology_config_identity_ignores_unused_home_anchors() {
    let dir = tempfile::tempdir().unwrap();
    let main_path = dir.path().join("main.db");
    let topology = sqlite_multi_backend_config(main_path.clone(), dir.path().join("comm.db"));
    let mut identities = Vec::new();
    for home in ["home-a", "home-b"] {
        for override_value in [None, main_path.to_str()] {
            let mut config = RuntimeConfig {
                db_path: Some(dir.path().join(home).join(".khive/khive.db")),
                actor_id: Some("config-anchor-test".to_string()),
                ..base_runtime_config_for_multi_backend()
            };
            let force_memory = normalize_redundant_db_override_with_source(
                &mut config,
                override_value,
                &topology.backends,
                None,
            )
            .unwrap();
            assert!(!force_memory);
            assert_eq!(config.db_path.as_ref(), Some(&main_path));
            identities.push(crate::server::compute_config_id(&config, Some(&topology)));
        }
    }
    assert!(identities.windows(2).all(|pair| pair[0] == pair[1]));
    assert!(!main_path.exists(), "normalization must not open storage");

    let other_main = dir.path().join("other-main.db");
    let other_topology = sqlite_multi_backend_config(other_main, dir.path().join("comm.db"));
    let mut other = RuntimeConfig {
        db_path: None,
        actor_id: Some("config-anchor-test".to_string()),
        ..base_runtime_config_for_multi_backend()
    };
    normalize_redundant_db_override(&mut other, None, &other_topology.backends).unwrap();
    assert_ne!(
        identities[0],
        crate::server::compute_config_id(&other, Some(&other_topology))
    );
}

#[test]
fn declared_topology_config_identity_preserves_memory_override() {
    let dir = tempfile::tempdir().unwrap();
    let topology =
        sqlite_multi_backend_config(dir.path().join("main.db"), dir.path().join("comm.db"));
    let mut memory = RuntimeConfig {
        db_path: None,
        actor_id: Some("config-anchor-test".to_string()),
        ..base_runtime_config_for_multi_backend()
    };
    assert!(
        normalize_redundant_db_override(&mut memory, Some(":memory:"), &topology.backends).unwrap()
    );
    assert_eq!(memory.db_path, None);
    let memory_id = crate::server::compute_config_id(&memory, Some(&topology));
    let mut persistent = memory.clone();
    assert!(!normalize_redundant_db_override(&mut persistent, None, &topology.backends).unwrap());
    assert_ne!(
        memory_id,
        crate::server::compute_config_id(&persistent, Some(&topology))
    );

    let memory_topology = memory_main_backend_config();
    let mut declared_memory = persistent;
    normalize_redundant_db_override(&mut declared_memory, None, &memory_topology.backends).unwrap();
    assert_eq!(declared_memory.db_path, None);
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn declared_topology_config_identity_matches_opened_runtime() {
    let dir = tempfile::tempdir().unwrap();
    let main_path = dir.path().join("main.db");
    let topology = sqlite_multi_backend_config(main_path.clone(), dir.path().join("comm.db"));
    let host = RuntimeConfig {
        db_path: Some(dir.path().join("daemon-home/.khive/khive.db")),
        actor_id: Some("config-anchor-test".to_string()),
        ..base_runtime_config_for_multi_backend()
    };
    // Capture the synthetic host's anchor instead of asking the legacy
    // wrapper to resolve an unrelated anchor from the test runner's HOME.
    let host_anchor = host.db_path.clone();
    let opened = build_registry_for_multi_backend_with_db_anchor(
        host,
        &topology,
        None,
        host_anchor.as_deref(),
    )
    .await
    .unwrap();
    assert_eq!(
        opened.default_runtime.config().db_path.as_ref(),
        Some(&main_path)
    );
    for override_value in [None, main_path.to_str()] {
        let mut client = RuntimeConfig {
            db_path: Some(dir.path().join("client-home/.khive/khive.db")),
            actor_id: Some("config-anchor-test".to_string()),
            ..base_runtime_config_for_multi_backend()
        };
        normalize_redundant_db_override(&mut client, override_value, &topology.backends).unwrap();
        assert_eq!(
            crate::server::compute_config_id(&client, Some(&topology)),
            opened.config_id
        );
    }
    assert!(!dir.path().join("daemon-home").exists());
    assert!(!dir.path().join("client-home").exists());
}

/// A declared `main` backend that is a symlink whose target does not
/// exist yet (first-open alias, e.g. `link.db -> target.db` written by a
/// provisioning step before khive has ever opened the database) must
/// still accept a `--db` override naming the symlink's target directly —
/// SQLite opens both spellings as the same file. The equivalence check
/// used to call `Path::exists()` first, which follows symlinks and
/// reports `false` for a dangling one, so it never resolved the link and
/// compared the literal alias path against the literal target path
/// instead, rejecting a legitimate no-op override as ambiguous.
#[tokio::test]
#[serial]
#[cfg(unix)]
#[serial_test::serial(config_ledger)]
async fn concrete_db_override_matching_declared_main_backend_via_dangling_symlink_is_accepted() {
    let dir = tempfile::tempdir().unwrap();
    let target_path = dir.path().join("target.db");
    let link_path = dir.path().join("link.db");
    std::os::unix::fs::symlink("target.db", &link_path).unwrap();
    assert!(
        !target_path.exists(),
        "target.db must not exist yet — this is the first-open case"
    );
    let secondary_path = dir.path().join("secondary.db");
    let khive_cfg = sqlite_multi_backend_config(link_path, secondary_path);
    let override_value = target_path.to_str().unwrap();
    let base_cfg = RuntimeConfig {
        db_path: khive_runtime::resolve_db_anchor(Some(override_value)),
        ..base_runtime_config_for_multi_backend()
    };

    let result = build_registry_for_multi_backend(base_cfg, &khive_cfg, Some(override_value)).await;

    if let Err(error) = result {
        panic!(
            "a --db override naming the file a dangling symlink's declared main \
                 backend points at must be accepted as the same database: {error}"
        );
    }
}

/// The no-side-effects equivalence check used to give up after checking
/// only the immediate parent directory: if that parent did not exist yet,
/// it returned the literal (non-canonicalized) absolute path instead of
/// continuing up to find and resolve a symlinked ancestor further up.
/// Reaching the same not-yet-created file through a symlinked directory
/// two levels up and through the real directory must canonicalize to the
/// identical path.
#[test]
#[serial]
#[cfg(unix)]
fn canonical_path_no_side_effects_resolves_symlinked_ancestor_before_missing_tail() {
    let dir = tempfile::tempdir().unwrap();
    let real_dir = dir.path().join("real");
    std::fs::create_dir(&real_dir).unwrap();
    let linked_dir = dir.path().join("linked");
    std::os::unix::fs::symlink(&real_dir, &linked_dir).unwrap();

    let via_symlink = linked_dir.join("sub").join("main.db");
    let via_real = real_dir.join("sub").join("main.db");
    assert!(!via_symlink.parent().unwrap().exists());
    assert!(!via_real.parent().unwrap().exists());

    let resolved_via_symlink = canonical_path_no_side_effects(&via_symlink).unwrap();
    let resolved_via_real = canonical_path_no_side_effects(&via_real).unwrap();

    assert_eq!(
        resolved_via_symlink, resolved_via_real,
        "a symlinked ancestor directory two levels above a not-yet-created file \
             must canonicalize to the same target as the real directory: {resolved_via_symlink:?} \
             vs {resolved_via_real:?}"
    );
}

include!("serve/daemon_store_tests.rs");

/// A `..` inside the not-yet-created tail used to be dropped (recorded as
/// an empty component), so `missing/../main.db` resolved under `missing/`
/// instead of collapsing back to the base directory — falsely conflicting
/// with a plain `main.db` override naming the same file. The missing tail
/// must collapse `.`/`..` lexically, which is safe precisely because a
/// nonexistent component cannot be a symlink.
#[test]
#[serial]
fn canonical_path_no_side_effects_collapses_parent_refs_in_missing_tail() {
    let dir = tempfile::tempdir().unwrap();
    let via_parent_ref = dir.path().join("missing").join("..").join("main.db");
    let direct = dir.path().join("main.db");
    assert!(!dir.path().join("missing").exists());

    let resolved_via_parent_ref = canonical_path_no_side_effects(&via_parent_ref).unwrap();
    let resolved_direct = canonical_path_no_side_effects(&direct).unwrap();

    assert_eq!(
        resolved_via_parent_ref, resolved_direct,
        "a parent-directory reference through a not-yet-created directory must \
             collapse to the same canonical path as the direct spelling"
    );
    assert!(
        !resolved_via_parent_ref
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir)),
        "the canonical form must not retain `..` components: {resolved_via_parent_ref:?}"
    );
}

/// A DANGLING symlink in the middle of the path must fail loud rather
/// than participate in the lexical `..` collapse: `missing/..` through a
/// symlink resolves relative to the link's TARGET, so treating it as a
/// plain nonexistent directory would silently equate two different files.
#[test]
#[serial]
#[cfg(unix)]
fn canonical_path_no_side_effects_rejects_dangling_ancestor_symlink() {
    let dir = tempfile::tempdir().unwrap();
    let dangling = dir.path().join("missing");
    std::os::unix::fs::symlink(dir.path().join("nowhere"), &dangling).unwrap();

    let via_dangling = dangling.join("..").join("main.db");
    let result = canonical_path_no_side_effects(&via_dangling);

    assert!(
        result.is_err(),
        "a dangling ancestor symlink must fail loud, not collapse lexically: \
             {result:?}"
    );
    let message = format!("{:#}", result.unwrap_err());
    assert!(
        message.contains("dangling symbolic link"),
        "the error must name the dangling link: {message}"
    );
}

/// A symlink pointing at itself used to recurse in
/// `canonical_path_no_side_effects` until the stack overflowed. The
/// bounded hop count must instead return an error naming the path.
#[test]
#[serial]
#[cfg(unix)]
fn canonical_path_no_side_effects_rejects_self_referential_symlink() {
    let dir = tempfile::tempdir().unwrap();
    let link_path = dir.path().join("link.db");
    std::os::unix::fs::symlink("link.db", &link_path).unwrap();

    let result = canonical_path_no_side_effects(&link_path);

    assert!(
        result.is_err(),
        "a self-referential symlink must fail loud, not hang or crash"
    );
}

/// The two-hop variant of the self-loop above: `a -> b -> a`. Must also
/// fail loud rather than recursing indefinitely.
#[test]
#[serial]
#[cfg(unix)]
fn canonical_path_no_side_effects_rejects_two_link_symlink_cycle() {
    let dir = tempfile::tempdir().unwrap();
    let link_a = dir.path().join("a.db");
    let link_b = dir.path().join("b.db");
    std::os::unix::fs::symlink("b.db", &link_a).unwrap();
    std::os::unix::fs::symlink("a.db", &link_b).unwrap();

    let result = canonical_path_no_side_effects(&link_a);

    assert!(
        result.is_err(),
        "a two-link symlink cycle must fail loud, not hang or crash"
    );
}

/// Issue #553: a concrete `--db` path override combined with declared
/// `[[backends]]` is ambiguous (which of N declared backends should it apply
/// to?) and must fail loud with a selectable-config remedy rather than
/// silently collapsing distinct backends onto one path.
#[tokio::test]
#[serial]
#[serial_test::serial(config_ledger)]
async fn concrete_db_override_with_backends_declared_is_rejected() {
    use khive_runtime::PackConfig;

    let khive_cfg = KhiveConfig {
        backends: vec![
            BackendConfig {
                name: "main".to_string(),
                kind: BackendKind::Memory,
                path: None,
                cache_mb: None,
                journal_mode: None,
                wal_ceiling_bytes: None,
                disk_reserve_bytes: None,
                disk_guard_deadline_ms: None,
                served_kinds: None,
                read_only: false,
            },
            BackendConfig {
                name: "secondary".to_string(),
                kind: BackendKind::Memory,
                path: None,
                cache_mb: None,
                journal_mode: None,
                wal_ceiling_bytes: None,
                disk_reserve_bytes: None,
                disk_guard_deadline_ms: None,
                served_kinds: None,
                read_only: false,
            },
        ],
        packs: {
            let mut m = std::collections::HashMap::new();
            m.insert(
                "comm".to_string(),
                PackConfig {
                    backend: "secondary".to_string(),
                    verbs_disabled: Vec::new(),
                    no_embed: false,
                },
            );
            m
        },
        ..KhiveConfig::default()
    };

    // `db_path` matches the concrete override passed below (the db-anchor
    // consistency guard requires this pairing) — the ambiguity rejection
    // this test exercises is a downstream check inside
    // `build_registry_for_multi_backend`, distinct from anchor drift.
    let base_cfg = RuntimeConfig {
        db_path: khive_runtime::resolve_db_anchor(Some("/tmp/some-explicit-override.db")),
        ..base_runtime_config_for_multi_backend()
    };

    let result = build_registry_for_multi_backend(
        base_cfg,
        &khive_cfg,
        Some("/tmp/some-explicit-override.db"),
    )
    .await;
    assert!(
        result.is_err(),
        "a concrete --db path override combined with declared [[backends]] must \
             be rejected as ambiguous"
    );
    if let Err(err) = result {
        let msg = err.to_string();
        assert!(
            msg.contains("./khive.toml")
                && msg.contains("<db-dir>/config.toml")
                && msg.contains("~/.khive/config.toml"),
            "remedy must name every searched config filename; got: {msg}"
        );
        assert!(
            msg.contains("--config <file>") && msg.contains("KHIVE_CONFIG"),
            "remedy must name the --config/KHIVE_CONFIG escape; got: {msg}"
        );
    }
}

/// Regression: the multi-backend boot path
/// MUST thread the configured actor identity (issue #75) into the registry,
/// exactly as the single-backend path does. If `with_actor_id` is dropped,
/// dispatch mints `ActorRef::anonymous()` and `comm.inbox` reverts to
/// party-line — silently re-opening the cross-actor leak #75 fixed. With a
/// configured actor `"actor-b"`, a message addressed to `"actor-a"` must NOT
/// appear in `actor-b`'s inbox, while one addressed to `"actor-b"` must.
#[tokio::test]
#[serial]
#[serial_test::serial(config_ledger)]
async fn multi_backend_preserves_actor_filtering() {
    use crate::tools::request::RequestParams;
    use khive_runtime::PackConfig;

    let khive_cfg = KhiveConfig {
        backends: vec![
            BackendConfig {
                name: "main".to_string(),
                kind: BackendKind::Memory,
                path: None,
                cache_mb: None,
                journal_mode: None,
                wal_ceiling_bytes: None,
                disk_reserve_bytes: None,
                disk_guard_deadline_ms: None,
                served_kinds: None,
                read_only: false,
            },
            BackendConfig {
                name: "secondary".to_string(),
                kind: BackendKind::Memory,
                path: None,
                cache_mb: None,
                journal_mode: None,
                wal_ceiling_bytes: None,
                disk_reserve_bytes: None,
                disk_guard_deadline_ms: None,
                served_kinds: None,
                read_only: false,
            },
        ],
        packs: {
            let mut m = std::collections::HashMap::new();
            m.insert(
                "comm".to_string(),
                PackConfig {
                    backend: "secondary".to_string(),
                    verbs_disabled: Vec::new(),
                    no_embed: false,
                },
            );
            m
        },
        ..KhiveConfig::default()
    };

    // Configured actor — the value #75 threads end-to-end.
    let base_cfg = RuntimeConfig {
        actor_id: Some("actor-b".to_string()),
        ..base_runtime_config_for_multi_backend()
    };

    let server = build_server_multi_backend(base_cfg, &khive_cfg, None)
        .await
        .expect("multi-backend boot must succeed");

    let dispatch = |ops: String| {
        let server = &server;
        async move {
            let resp = server
                .dispatch_request_local(RequestParams {
                    plan: None,
                    ops,
                    presentation: None,
                    presentation_per_op: None,
                    save_to: None,
                    format: None,
                    format_per_op: None,
                    request_id: None,
                })
                .await
                .expect("dispatch must not error");
            serde_json::from_str::<serde_json::Value>(&resp).expect("valid JSON")
        }
    };

    // One message to a different actor, one explicit message to ourselves.
    let to_a = dispatch(r#"comm.send(to="actor-a", content="for-a")"#.to_string()).await;
    assert_eq!(to_a["results"][0]["ok"].as_bool(), Some(true), "{to_a}");
    let to_b =
        dispatch(r#"comm.send(to="actor-b", content="for-b", self_send=true)"#.to_string()).await;
    assert_eq!(to_b["results"][0]["ok"].as_bool(), Some(true), "{to_b}");

    // Inbox for the configured actor (actor-b) must be filtered by to_actor.
    let inbox = dispatch(r#"comm.inbox()"#.to_string()).await;
    let result = &inbox["results"][0]["result"];
    let messages = result["messages"]
        .as_array()
        .expect("inbox returns a messages array");

    let contents: Vec<&str> = messages
        .iter()
        .filter_map(|m| m["content"].as_str())
        .collect();
    assert!(
        contents.contains(&"for-b"),
        "actor-b must see the message addressed to it; got {contents:?}"
    );
    assert!(
        !contents.contains(&"for-a"),
        "actor-b must NOT see the message addressed to actor-a (leak #75); \
             got {contents:?} — actor identity was not threaded into the multi-backend registry"
    );
}

/// Negative test: `[[backends]]` is declared but there is no entry named
/// `"main"`. `build_server_multi_backend` must return an error whose
/// message mentions `"main"` so operators know what to fix.
#[tokio::test]
#[serial]
#[serial_test::serial(config_ledger)]
async fn multi_backend_missing_main_returns_error_mentioning_main() {
    let khive_cfg = KhiveConfig {
        backends: vec![BackendConfig {
            name: "secondary".to_string(), // intentionally NOT "main"
            kind: BackendKind::Memory,
            path: None,
            cache_mb: None,
            journal_mode: None,
            wal_ceiling_bytes: None,
            disk_reserve_bytes: None,
            disk_guard_deadline_ms: None,
            served_kinds: None,
            read_only: false,
        }],
        packs: std::collections::HashMap::new(),
        ..KhiveConfig::default()
    };

    let base_cfg = base_runtime_config_for_multi_backend();

    let result = build_server_multi_backend(base_cfg, &khive_cfg, None).await;
    assert!(
        result.is_err(),
        "missing main backend must produce an error"
    );
    // Neither unwrap_err nor expect_err work because KhiveMcpServer is not Debug.
    // Extract the error via match instead.
    if let Err(err) = result {
        assert!(
            err.to_string().contains("main"),
            "error message must mention \"main\"; got: {err}"
        );
    }
}

/// Regression for MCP-AUD-001 / #419: a pack explicitly configured to a
/// backend that has no matching `[[backends]]` entry must fail closed
/// instead of silently falling back to `main`. `build_registry_for_multi_backend`
/// must return an `Err` mentioning the pack, the requested backend, and the
/// defined backends.
#[tokio::test]
#[serial]
#[serial_test::serial(config_ledger)]
async fn multi_backend_registry_rejects_undefined_pack_backend() {
    use khive_runtime::PackConfig;

    let khive_cfg = KhiveConfig {
        backends: vec![BackendConfig {
            name: "main".to_string(),
            kind: BackendKind::Memory,
            path: None,
            cache_mb: None,
            journal_mode: None,
            wal_ceiling_bytes: None,
            disk_reserve_bytes: None,
            disk_guard_deadline_ms: None,
            served_kinds: None,
            read_only: false,
        }],
        packs: {
            let mut m = std::collections::HashMap::new();
            m.insert(
                "comm".to_string(),
                PackConfig {
                    backend: "archive".to_string(),
                    verbs_disabled: Vec::new(),
                    no_embed: false,
                },
            );
            m
        },
        ..KhiveConfig::default()
    };

    let base_cfg = base_runtime_config_for_multi_backend();

    let result = build_registry_for_multi_backend(base_cfg, &khive_cfg, None).await;
    assert!(
        result.is_err(),
        "an undeclared configured pack backend must be a startup error, not a silent \
             fallback to main"
    );
    // MultiBackendRegistry does not implement Debug, so expect_err/unwrap_err are
    // unavailable; extract the error via match instead (same pattern as
    // multi_backend_missing_main_returns_error_mentioning_main above).
    if let Err(err) = result {
        let msg = err.to_string();
        assert!(
            msg.contains("packs.comm"),
            "error must name the pack; got: {msg}"
        );
        assert!(
            msg.contains("archive"),
            "error must name the undeclared backend; got: {msg}"
        );
        assert!(
            msg.contains("main"),
            "error must list the defined backends; got: {msg}"
        );
    }
}

/// Same regression as `multi_backend_registry_rejects_undefined_pack_backend`
/// but through the `build_server_multi_backend` public builder, which has its
/// own independent per-pack backend resolution loop.
#[tokio::test]
#[serial]
#[serial_test::serial(config_ledger)]
async fn multi_backend_server_rejects_undefined_pack_backend() {
    use khive_runtime::PackConfig;

    let khive_cfg = KhiveConfig {
        backends: vec![BackendConfig {
            name: "main".to_string(),
            kind: BackendKind::Memory,
            path: None,
            cache_mb: None,
            journal_mode: None,
            wal_ceiling_bytes: None,
            disk_reserve_bytes: None,
            disk_guard_deadline_ms: None,
            served_kinds: None,
            read_only: false,
        }],
        packs: {
            let mut m = std::collections::HashMap::new();
            m.insert(
                "comm".to_string(),
                PackConfig {
                    backend: "archive".to_string(),
                    verbs_disabled: Vec::new(),
                    no_embed: false,
                },
            );
            m
        },
        ..KhiveConfig::default()
    };

    let base_cfg = base_runtime_config_for_multi_backend();

    let result = build_server_multi_backend(base_cfg, &khive_cfg, None).await;
    assert!(
        result.is_err(),
        "an undeclared configured pack backend must be a startup error, not a silent \
             fallback to main"
    );
    if let Err(err) = result {
        let msg = err.to_string();
        assert!(
            msg.contains("packs.comm"),
            "error must name the pack; got: {msg}"
        );
        assert!(
            msg.contains("archive"),
            "error must name the undeclared backend; got: {msg}"
        );
        assert!(
            msg.contains("main"),
            "error must list the defined backends; got: {msg}"
        );
    }
}

/// B-SHOULD-FIX-1 (SAFETY): A backend opened with `read_only = true` must
/// reject write operations. Verified by opening the file backend read-only and
/// confirming that writing through `apply_pack_ddl_statements` errors (the
/// writer has PRAGMA query_only = ON).
#[test]
fn read_only_backend_rejects_writes() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("ro_test.db");

    // Create a writable backend first so the file exists.
    let rw = StorageBackend::sqlite_for_test(&db_path).expect("rw backend");
    rw.apply_pack_ddl_statements(&["CREATE TABLE IF NOT EXISTS ro_check (id INTEGER PRIMARY KEY)"])
        .expect("DDL on rw backend");
    drop(rw);
    #[cfg(unix)]
    freeze_snapshot_sidecars(&db_path);

    // Re-open read-only and confirm writes fail.
    let ro = StorageBackend::sqlite_read_only(&db_path).expect("ro backend");
    let result = ro.apply_pack_ddl_statements(&["INSERT INTO ro_check (id) VALUES (1)"]);
    assert!(
        result.is_err(),
        "write to a read-only backend must fail; got Ok(())"
    );
    assert!(
        checkpoint_pool_for(&ro).is_none(),
        "read-only backends must not drive checkpoint or WAL sweep writers"
    );
}

#[test]
fn read_only_backend_open_does_not_create_missing_parent_or_database() {
    let dir = tempfile::tempdir().unwrap();
    let parent = dir.path().join("missing-parent");
    let db_path = parent.join("missing.db");
    let config = BackendConfig {
        name: "archive".to_string(),
        kind: BackendKind::Sqlite,
        path: Some(db_path.clone()),
        cache_mb: None,
        journal_mode: None,
        wal_ceiling_bytes: None,
        disk_reserve_bytes: None,
        disk_guard_deadline_ms: None,
        served_kinds: None,
        read_only: true,
    };

    let canonical = canonical_backend_path(&config)
        .expect("read-only identity resolution must be lexical and side-effect free");
    assert!(canonical.is_some());
    assert!(
        !parent.exists(),
        "canonical backend identity must not create a missing read-only parent"
    );

    let error = match open_backend(&config, None) {
        Ok(_) => panic!("missing read-only snapshot must fail"),
        Err(error) => error,
    };
    assert!(
        error.to_string().contains("read-only open"),
        "error must identify the read-only open: {error}"
    );
    assert!(!parent.exists(), "read-only boot must not create parents");
    assert!(
        !db_path.exists(),
        "read-only boot must not create a database"
    );
}

#[cfg(unix)]
#[test]
fn multi_backend_requires_read_only_mode_to_be_declared_explicitly() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("chmod_snapshot.db");
    drop(StorageBackend::sqlite_for_test(&db_path).expect("create snapshot source"));

    let mut permissions = std::fs::metadata(&db_path).unwrap().permissions();
    permissions.set_mode(0o444);
    std::fs::set_permissions(&db_path, permissions).unwrap();
    freeze_snapshot_sidecars(&db_path);

    let config = BackendConfig {
        name: "archive".to_string(),
        kind: BackendKind::Sqlite,
        path: Some(db_path),
        cache_mb: None,
        journal_mode: None,
        wal_ceiling_bytes: None,
        disk_reserve_bytes: None,
        disk_guard_deadline_ms: None,
        served_kinds: None,
        read_only: false,
    };
    let error = match open_backend(&config, None) {
        Ok(_) => panic!("an undeclared multi-backend storage-mode change must fail closed"),
        Err(error) => error,
    };
    let message = error.to_string();
    assert!(message.contains("read_only = true"), "{message}");
    assert!(message.contains("config identity"), "{message}");
}

#[tokio::test]
#[serial]
#[serial(config_ledger)]
async fn multi_backend_read_only_construction_and_pack_schema_paths_acquire_no_writer() {
    use khive_runtime::PackConfig;

    let dir = tempfile::tempdir().unwrap();
    let main_path = dir.path().join("main-snapshot.db");
    let comm_path = dir.path().join("comm-snapshot.db");
    let config_for = |read_only: bool| KhiveConfig {
        backends: vec![
            BackendConfig {
                name: BackendId::MAIN.to_string(),
                kind: BackendKind::Sqlite,
                path: Some(main_path.clone()),
                cache_mb: None,
                journal_mode: None,
                wal_ceiling_bytes: None,
                disk_reserve_bytes: None,
                disk_guard_deadline_ms: None,
                served_kinds: None,
                read_only,
            },
            BackendConfig {
                name: "comm-store".to_string(),
                kind: BackendKind::Sqlite,
                path: Some(comm_path.clone()),
                cache_mb: None,
                journal_mode: None,
                wal_ceiling_bytes: None,
                disk_reserve_bytes: None,
                disk_guard_deadline_ms: None,
                served_kinds: None,
                read_only,
            },
        ],
        packs: HashMap::from([(
            "comm".to_string(),
            PackConfig {
                backend: "comm-store".to_string(),
                verbs_disabled: Vec::new(),
                no_embed: false,
            },
        )]),
        ..KhiveConfig::default()
    };

    let writable = build_registry_for_multi_backend_inner(
        base_runtime_config_for_multi_backend(),
        &config_for(false),
        None,
    )
    .await
    .expect("prepare exact-current core and pack schemas");
    let mut writer_joins = Vec::new();
    if let Some(join) = writable
        .default_runtime
        .backend()
        .pool()
        .take_writer_task_join()
    {
        writer_joins.push(join);
    }
    for runtime in writable.per_pack_runtimes.values() {
        if let Some(join) = runtime.backend().pool().take_writer_task_join() {
            writer_joins.push(join);
        }
    }
    drop(writable);
    for join in writer_joins {
        tokio::time::timeout(std::time::Duration::from_secs(5), join)
            .await
            .expect("writer task must settle before freezing the snapshot")
            .expect("writer task exits cleanly");
    }

    for path in [&main_path, &comm_path] {
        let conn = rusqlite::Connection::open(path).unwrap();
        let mode: String = conn
            .pragma_update_and_check(None, "journal_mode", "DELETE", |row| row.get(0))
            .unwrap();
        assert_eq!(mode.to_ascii_lowercase(), "delete");
    }

    let snapshot = build_registry_for_multi_backend_inner(
        base_runtime_config_for_multi_backend(),
        &config_for(true),
        None,
    )
    .await
    .expect("open both declared backends for inspection");

    assert_eq!(
        snapshot
            .default_runtime
            .backend()
            .pool()
            .writer_acquisition_snapshot(),
        khive_db::pool::WriterAcquisitionSnapshot::default(),
        "main snapshot construction, exact-ledger validation, and kg pack boot must stay \
             writer-free"
    );
    assert!(
        snapshot.default_runtime.backend().pool().max_readers() > 0,
        "the main rollback-journal snapshot must retain a dedicated reader pool"
    );
    for (pack, runtime) in &snapshot.per_pack_runtimes {
        assert_eq!(
            runtime.backend().pool().writer_acquisition_snapshot(),
            khive_db::pool::WriterAcquisitionSnapshot::default(),
            "pack {pack:?} snapshot boot must keep its construction-inclusive writer \
                 baseline at zero"
        );
        assert!(
            runtime.backend().pool().max_readers() > 0,
            "pack {pack:?} must read its rollback-journal snapshot through a dedicated \
                 reader"
        );
    }
}

#[cfg(any(feature = "channel-email", feature = "channel-telegram"))]
#[tokio::test]
#[serial]
#[serial(config_ledger)]
async fn mixed_topology_channel_admission_follows_the_runtime_that_backs_each_loop() {
    use clap::Parser;
    use khive_runtime::PackConfig;

    let dir = tempfile::tempdir().unwrap();
    let main_path = dir.path().join("main-channel.db");
    let comm_path = dir.path().join("comm-channel.db");
    let config_for = |main_read_only: bool, comm_read_only: bool| KhiveConfig {
        backends: vec![
            BackendConfig {
                name: BackendId::MAIN.to_string(),
                kind: BackendKind::Sqlite,
                path: Some(main_path.clone()),
                cache_mb: None,
                journal_mode: None,
                wal_ceiling_bytes: None,
                disk_reserve_bytes: None,
                disk_guard_deadline_ms: None,
                served_kinds: None,
                read_only: main_read_only,
            },
            BackendConfig {
                name: "comm-store".to_string(),
                kind: BackendKind::Sqlite,
                path: Some(comm_path.clone()),
                cache_mb: None,
                journal_mode: None,
                wal_ceiling_bytes: None,
                disk_reserve_bytes: None,
                disk_guard_deadline_ms: None,
                served_kinds: None,
                read_only: comm_read_only,
            },
        ],
        packs: HashMap::from([(
            "comm".to_string(),
            PackConfig {
                backend: "comm-store".to_string(),
                verbs_disabled: Vec::new(),
                no_embed: false,
            },
        )]),
        ..KhiveConfig::default()
    };

    let seeded = build_registry_for_multi_backend_inner(
        base_runtime_config_for_multi_backend(),
        &config_for(false, false),
        None,
    )
    .await
    .expect("seed exact-current snapshots");
    drop(seeded);
    #[cfg(unix)]
    freeze_snapshot_sidecars(&comm_path);
    let daemon = Args::parse_from(["mcp", "--daemon"]);

    let comm_snapshot = build_registry_for_multi_backend_inner(
        base_runtime_config_for_multi_backend(),
        &config_for(false, true),
        None,
    )
    .await
    .expect("writable kg plus read-only comm topology");
    let server =
        build_server_from_multi_backend_registry(comm_snapshot, &config_for(false, true), None);
    let admission = channel_loop_plan(&server, &daemon);
    assert!(
        !admission.inbound_poll,
        "comm.ingest/cursor/heartbeat are backed by the read-only comm runtime"
    );
    assert!(
        !admission.outbound_delivery,
        "the outbox scan/claim/mark also run on the read-only comm runtime, so no \
             external send task may start"
    );
    drop(server);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        freeze_snapshot_sidecars(&main_path);
        // The second arm reopens comm writable, so its sidecars must thaw.
        for suffix in ["-wal", "-shm"] {
            let mut name = comm_path.file_name().expect("db file name").to_os_string();
            name.push(suffix);
            let sidecar = comm_path.parent().expect("db parent dir").join(name);
            if sidecar.exists() {
                let mut permissions = std::fs::metadata(&sidecar)
                    .expect("sidecar metadata")
                    .permissions();
                permissions.set_mode(0o644);
                std::fs::set_permissions(&sidecar, permissions).expect("thaw sidecar");
            }
        }
    }

    let kg_snapshot = build_registry_for_multi_backend_inner(
        base_runtime_config_for_multi_backend(),
        &config_for(true, false),
        None,
    )
    .await
    .expect("read-only kg plus writable comm topology");
    let server =
        build_server_from_multi_backend_registry(kg_snapshot, &config_for(true, false), None);
    let admission = channel_loop_plan(&server, &daemon);
    assert!(
        admission.inbound_poll,
        "comm.ingest/cursor/heartbeat are backed by the writable comm runtime"
    );
    assert!(
        admission.outbound_delivery,
        "the outbox scan/claim/mark run on the writable comm runtime — a read-only kg/main \
             no longer gates external sends"
    );
}

/// The server built from a multi-backend registry reads admission from the
/// blob pack's own runtime: comm on a writable backend and blob on a
/// read-only one must not poll, and must still deliver outbound mail.
#[cfg(any(feature = "channel-email", feature = "channel-telegram"))]
#[tokio::test]
#[serial]
#[serial(config_ledger)]
async fn mixed_topology_refuses_inbound_polling_when_the_blob_backend_is_read_only() {
    use clap::Parser;
    use khive_runtime::PackConfig;

    let dir = tempfile::tempdir().unwrap();
    let main_path = dir.path().join("main-blob-admission.db");
    let blob_path = dir.path().join("blob-admission.db");
    let blob_root = dir.path().join("blob-objects");
    let config_for = |blob_read_only: bool| KhiveConfig {
        backends: vec![
            BackendConfig {
                name: BackendId::MAIN.to_string(),
                kind: BackendKind::Sqlite,
                path: Some(main_path.clone()),
                cache_mb: None,
                journal_mode: None,
                served_kinds: None,
                read_only: false,
                wal_ceiling_bytes: None,
                disk_reserve_bytes: None,
                disk_guard_deadline_ms: None,
            },
            BackendConfig {
                name: "blob-store".to_string(),
                kind: BackendKind::Sqlite,
                path: Some(blob_path.clone()),
                cache_mb: None,
                journal_mode: None,
                served_kinds: None,
                read_only: blob_read_only,
                wal_ceiling_bytes: None,
                disk_reserve_bytes: None,
                disk_guard_deadline_ms: None,
            },
        ],
        packs: HashMap::from([(
            "blob".to_string(),
            PackConfig {
                backend: "blob-store".to_string(),
                verbs_disabled: Vec::new(),
                no_embed: false,
            },
        )]),
        storage: StorageSectionConfig {
            blob: Some(BlobConfig::Fs {
                root: Some(blob_root.to_string_lossy().into_owned()),
                floor_bytes: Some(0),
            }),
        },
        ..KhiveConfig::default()
    };
    let base_config = || {
        let mut config = base_runtime_config_for_multi_backend();
        config.packs = vec!["kg".to_string(), "comm".to_string(), "blob".to_string()];
        config
    };

    let seeded = build_registry_for_multi_backend_inner(base_config(), &config_for(false), None)
        .await
        .expect("seed exact-current snapshots");
    drop(seeded);
    #[cfg(unix)]
    freeze_snapshot_sidecars(&blob_path);
    let daemon = Args::parse_from(["mcp", "--daemon"]);

    let snapshot = build_registry_for_multi_backend_inner(base_config(), &config_for(true), None)
        .await
        .expect("writable comm plus read-only blob topology");
    let server = build_server_from_multi_backend_registry(snapshot, &config_for(true), None);
    let admission = channel_loop_plan(&server, &daemon);
    assert!(
        !admission.inbound_poll,
        "quarantined originals are published through the read-only blob runtime"
    );
    assert!(admission.inbound_blocked_by_read_only_blob);
    assert!(
        admission.outbound_delivery,
        "outbound delivery runs on the writable comm runtime and does not use blob"
    );
}

/// RAII guard: redirects `HOME` and restores the prior value on drop.
struct HomeGuard {
    original: Option<std::ffi::OsString>,
}

impl HomeGuard {
    fn redirect_to(dir: &std::path::Path) -> Self {
        let original = std::env::var_os("HOME");
        std::env::set_var("HOME", dir);
        Self { original }
    }
}

impl Drop for HomeGuard {
    fn drop(&mut self) {
        match &self.original {
            Some(h) => std::env::set_var("HOME", h),
            None => std::env::remove_var("HOME"),
        }
    }
}

include!("serve_wal_policy_alias_tests.rs");

#[tokio::test]
async fn targeted_secondary_rejects_conflicting_physical_alias_modes_before_open() {
    let dir = tempfile::tempdir().expect("temp dir");
    let aliased = dir.path().join("must-not-be-created.db");
    let khive_cfg = KhiveConfig {
        backends: vec![
            BackendConfig {
                name: BackendId::MAIN.to_string(),
                kind: BackendKind::Memory,
                path: None,
                cache_mb: None,
                journal_mode: None,
                wal_ceiling_bytes: None,
                disk_reserve_bytes: None,
                disk_guard_deadline_ms: None,
                served_kinds: None,
                read_only: false,
            },
            BackendConfig {
                name: "archive-ro".to_string(),
                kind: BackendKind::Sqlite,
                path: Some(aliased.clone()),
                cache_mb: None,
                journal_mode: None,
                wal_ceiling_bytes: None,
                disk_reserve_bytes: None,
                disk_guard_deadline_ms: None,
                served_kinds: None,
                read_only: true,
            },
            BackendConfig {
                name: "archive-rw".to_string(),
                kind: BackendKind::Sqlite,
                path: Some(aliased.clone()),
                cache_mb: None,
                journal_mode: None,
                wal_ceiling_bytes: None,
                disk_reserve_bytes: None,
                disk_guard_deadline_ms: None,
                served_kinds: None,
                read_only: false,
            },
        ],
        ..KhiveConfig::default()
    };

    let error = migrate_configured_storage_topology(
        base_runtime_config_for_multi_backend(),
        &khive_cfg,
        None,
        Some("archive-rw"),
    )
    .await
    .expect_err("targeted migration must apply full-topology alias validation");
    assert!(error.to_string().contains("same access mode"), "{error:#}");
    assert!(
        !aliased.exists(),
        "alias validation must fail before opening or creating the selected database"
    );
}

#[tokio::test]
async fn main_alias_target_marks_physical_target_names_not_prerequisite() {
    let dir = tempfile::tempdir().expect("temp dir");
    let main = dir.path().join("main.db");
    let secondary = dir.path().join("secondary.db");
    let khive_cfg = KhiveConfig {
        backends: vec![
            BackendConfig {
                name: BackendId::MAIN.to_string(),
                kind: BackendKind::Sqlite,
                path: Some(main.clone()),
                cache_mb: None,
                journal_mode: None,
                wal_ceiling_bytes: None,
                disk_reserve_bytes: None,
                disk_guard_deadline_ms: None,
                served_kinds: None,
                read_only: false,
            },
            BackendConfig {
                name: "main-alias".to_string(),
                kind: BackendKind::Sqlite,
                path: Some(main),
                cache_mb: None,
                journal_mode: None,
                wal_ceiling_bytes: None,
                disk_reserve_bytes: None,
                disk_guard_deadline_ms: None,
                served_kinds: None,
                read_only: false,
            },
            BackendConfig {
                name: "secondary".to_string(),
                kind: BackendKind::Sqlite,
                path: Some(secondary),
                cache_mb: None,
                journal_mode: None,
                wal_ceiling_bytes: None,
                disk_reserve_bytes: None,
                disk_guard_deadline_ms: None,
                served_kinds: None,
                read_only: false,
            },
        ],
        ..KhiveConfig::default()
    };

    let statuses = migrate_configured_storage_topology(
        base_runtime_config_for_multi_backend(),
        &khive_cfg,
        None,
        Some("main-alias"),
    )
    .await
    .expect("an alias of main must run the full prerequisite topology");
    let status = |name: &str| {
        statuses
            .iter()
            .find(|status| status.backend == name)
            .unwrap_or_else(|| panic!("missing status for {name}"))
    };
    assert!(!status(BackendId::MAIN).prerequisite);
    assert!(!status("main-alias").prerequisite);
    assert!(status("secondary").prerequisite);
}

#[test]
fn force_memory_makes_a_file_alias_target_independent_from_main() {
    let dir = tempfile::tempdir().expect("temp dir");
    let khive_cfg = duplicate_sqlite_path_config(&dir.path().join("unused.db"));
    assert_eq!(
        configured_storage_check_targets(&khive_cfg, Some(":memory:"), Some("alias"))
            .expect("forced-memory target plan"),
        vec!["alias".to_string()],
        "forced-memory configured names are distinct ephemeral databases"
    );
}

#[cfg(any(unix, windows))]
#[test]
fn equal_canonical_paths_stay_one_target_when_identity_reads_differ() {
    let dir = tempfile::tempdir().expect("temp dir");
    let a = dir.path().join("a.db");
    let b = dir.path().join("b.db");
    std::fs::write(&a, b"").expect("first file");
    std::fs::write(&b, b"").expect("second file");
    let a_id = file_identity(&a).expect("first identity");
    let b_id = file_identity(&b).expect("second identity");
    assert_ne!(a_id, b_id);

    // The file was replaced between the two identity reads: the paths are
    // equal, so the identities must not separate them.
    assert!(same_database_target(&a, &a, Some(a_id), Some(b_id)));
    // One or both identity reads failed.
    assert!(same_database_target(&a, &a, Some(a_id), None));
    assert!(same_database_target(&a, &a, None, Some(a_id)));
    assert!(same_database_target(&a, &a, None, None));
}

#[cfg(any(unix, windows))]
#[test]
fn matching_identity_joins_distinct_paths_but_a_missing_identity_does_not() {
    let dir = tempfile::tempdir().expect("temp dir");
    let a = dir.path().join("a.db");
    let b = dir.path().join("b.db");
    std::fs::write(&a, b"").expect("first file");
    std::fs::write(&b, b"").expect("second file");
    let a_id = file_identity(&a).expect("first identity");
    let b_id = file_identity(&b).expect("second identity");
    assert_ne!(a_id, b_id);

    // Distinct paths with one physical identity (a hard link) are one database.
    assert!(same_database_target(&a, &b, Some(a_id), Some(a_id)));
    // Distinct paths with distinct identities are two databases.
    assert!(!same_database_target(&a, &b, Some(a_id), Some(b_id)));
    // Distinct paths cannot be joined without both identities.
    assert!(!same_database_target(&a, &b, Some(a_id), None));
    assert!(!same_database_target(&a, &b, None, Some(b_id)));
    assert!(!same_database_target(&a, &b, None, None));
}

fn memory_main_backend_config() -> KhiveConfig {
    KhiveConfig {
        backends: vec![BackendConfig {
            name: "main".to_string(),
            kind: BackendKind::Memory,
            path: None,
            cache_mb: None,
            journal_mode: None,
            wal_ceiling_bytes: None,
            disk_reserve_bytes: None,
            disk_guard_deadline_ms: None,
            served_kinds: None,
            read_only: false,
        }],
        ..KhiveConfig::default()
    }
}

fn assert_db_anchor_drift<T>(result: anyhow::Result<T>) {
    match result {
            Err(error) => assert!(
                error.to_string().contains("db-path resolution drift"),
                "legacy builder must reject raw db input that disagrees with the resolved config: {error}"
            ),
            Ok(_) => panic!("legacy builder accepted raw db input that disagrees with the resolved config"),
        }
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn legacy_registry_rejects_mismatched_explicit_db_override() {
    let base_cfg = RuntimeConfig {
        db_path: Some(PathBuf::from("/tmp/khive-resolved.db")),
        ..base_runtime_config_for_multi_backend()
    };

    assert_db_anchor_drift(
        build_registry_for_multi_backend(
            base_cfg,
            &memory_main_backend_config(),
            Some("/tmp/khive-raw.db"),
        )
        .await,
    );
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn legacy_server_rejects_mismatched_explicit_db_override() {
    let base_cfg = RuntimeConfig {
        db_path: Some(PathBuf::from("/tmp/khive-resolved.db")),
        ..base_runtime_config_for_multi_backend()
    };

    assert_db_anchor_drift(
        build_server_multi_backend(
            base_cfg,
            &memory_main_backend_config(),
            Some("/tmp/khive-raw.db"),
        )
        .await,
    );
}

#[tokio::test]
#[serial]
#[serial_test::serial(config_ledger)]
async fn legacy_registry_rejects_unset_db_after_home_changes() {
    if crate::test_isolation::rerun_with_private_home() {
        return;
    }

    let first_home = tempfile::tempdir().unwrap();
    let _home_guard = HomeGuard::redirect_to(first_home.path());
    let base_cfg = base_runtime_config_for_multi_backend();
    let second_home = tempfile::tempdir().unwrap();
    std::env::set_var("HOME", second_home.path());

    assert_db_anchor_drift(
        build_registry_for_multi_backend(base_cfg, &memory_main_backend_config(), None).await,
    );
}

#[tokio::test]
#[serial]
#[serial_test::serial(config_ledger)]
async fn legacy_server_rejects_unset_db_after_home_changes() {
    if crate::test_isolation::rerun_with_private_home() {
        return;
    }

    let first_home = tempfile::tempdir().unwrap();
    let _home_guard = HomeGuard::redirect_to(first_home.path());
    let base_cfg = base_runtime_config_for_multi_backend();
    let second_home = tempfile::tempdir().unwrap();
    std::env::set_var("HOME", second_home.path());

    assert_db_anchor_drift(
        build_server_multi_backend(base_cfg, &memory_main_backend_config(), None).await,
    );
}

/// B-SHOULD-FIX-2 (data safety): Two [[backends]] entries whose sqlite paths
/// canonicalize to the same file must share a single Arc<StorageBackend> and
/// run migrations only once. Verified by using two names that differ only by
/// `./` prefix while pointing at the same absolute path.
#[tokio::test]
#[serial]
#[serial_test::serial(config_ledger)]
async fn duplicate_sqlite_paths_deduplicated_to_single_backend() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("shared.db");
    let khive_cfg = duplicate_sqlite_path_config(&db_path);

    let base_cfg = base_runtime_config_for_multi_backend();

    // Must boot successfully (dedup prevents double-migration / SQLITE_BUSY).
    let result = build_server_multi_backend(base_cfg, &khive_cfg, None).await;
    if let Err(ref e) = result {
        panic!(
            "two backends with the same canonical path must share one Arc and boot ok; got: {e}"
        );
    }
}

#[tokio::test]
#[serial]
#[serial_test::serial(config_ledger)]
async fn duplicate_sqlite_aliases_reject_conflicting_read_only_modes() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("shared-mode.db");
    let mut khive_cfg = duplicate_sqlite_path_config(&db_path);
    assert!(khive_cfg.backends.len() >= 2);
    khive_cfg.backends[1].read_only = true;

    let error =
        match build_server_multi_backend(base_runtime_config_for_multi_backend(), &khive_cfg, None)
            .await
        {
            Ok(_) => panic!("one physical database cannot be both writable and read-only"),
            Err(error) => error,
        };
    let message = error.to_string();
    assert!(message.contains("same physical database"), "{message}");
    assert!(message.contains("read_only"), "{message}");
}

#[cfg(unix)]
#[test]
fn hard_linked_backend_aliases_must_agree_on_access_mode() {
    let dir = tempfile::tempdir().unwrap();
    let database = dir.path().join("main.db");
    let hard_link = dir.path().join("archive.db");
    std::fs::write(&database, b"").unwrap();
    std::fs::hard_link(&database, &hard_link).unwrap();

    let mut config = duplicate_sqlite_path_config(&database);
    config.backends[1].path = Some(hard_link);
    config.backends[1].read_only = true;
    let error = validate_effective_backend_alias_modes(&config.backends)
        .expect_err("hard links to one database cannot have conflicting modes");
    let message = error.to_string();
    assert!(message.contains("same physical database"), "{message}");
    assert!(message.contains("read_only"), "{message}");
}

#[cfg(unix)]
#[tokio::test]
#[serial]
#[serial_test::serial(config_ledger)]
async fn hard_linked_backend_aliases_share_one_open_backend() {
    let dir = tempfile::tempdir().unwrap();
    let database = dir.path().join("main.db");
    let hard_link = dir.path().join("archive.db");
    rusqlite::Connection::open(&database).unwrap();
    std::fs::hard_link(&database, &hard_link).unwrap();

    let mut config = duplicate_sqlite_path_config(&database);
    config.backends[1].path = Some(hard_link);
    let topology = prepare_configured_storage_topology(
        base_runtime_config_for_multi_backend(),
        &config,
        None,
        StorageTopologyPurpose::Serving,
        None,
        None,
    )
    .await
    .unwrap();
    assert!(Arc::ptr_eq(
        &topology.backends["main"],
        &topology.backends["alias"]
    ));
}

#[cfg(unix)]
#[test]
fn opened_backend_identity_rejects_snapshot_to_open_aba_swap() {
    let dir = tempfile::tempdir().unwrap();
    let main = dir.path().join("main.db");
    let alias = dir.path().join("alias.db");
    let replacement = dir.path().join("replacement.db");
    for (path, marker) in [(&main, "original"), (&replacement, "replacement")] {
        let conn = rusqlite::Connection::open(path).unwrap();
        conn.execute_batch(&format!("CREATE TABLE {marker} (id INTEGER)"))
            .unwrap();
    }
    std::fs::hard_link(&main, &alias).unwrap();
    let original_identity = file_identity(&main).unwrap();
    let replacement_identity = file_identity(&replacement).unwrap();
    assert_ne!(original_identity, replacement_identity);
    let mut config = duplicate_sqlite_path_config(&main);
    config.backends[1].path = Some(alias.clone());
    for backend in &mut config.backends {
        backend.read_only = true;
    }

    let mut opened_main = false;
    let mut opened_alias = false;
    let error = open_effective_backends_with(
        &RuntimeConfig::default(),
        &config.backends,
        None,
        |cfg, max_readers, _policy| {
            if cfg.name == "main" {
                let staged_replacement = dir.path().join("staged-replacement.db");
                std::fs::hard_link(&replacement, &staged_replacement).unwrap();
                std::fs::rename(&staged_replacement, &main).unwrap();
                let backend = open_backend(cfg, max_readers)?;
                opened_main = true;
                assert_eq!(file_identity(&main), Some(replacement_identity));
                let staged_original = dir.path().join("staged-original.db");
                std::fs::hard_link(&alias, &staged_original).unwrap();
                std::fs::rename(&staged_original, &main).unwrap();
                Ok(backend)
            } else {
                opened_alias = true;
                open_backend(cfg, max_readers)
            }
        },
    )
    .err()
    .expect("the opened replacement must not be cached under the original inode");
    assert!(opened_main);
    assert!(
        !opened_alias,
        "reject before alias routing or schema preparation"
    );
    assert_eq!(file_identity(&main), Some(original_identity));
    assert_eq!(file_identity(&alias), Some(original_identity));
    let message = error.to_string();
    assert!(message.contains("identity changed"), "{message}");
    assert!(message.contains("opened="), "{message}");
}

#[cfg(unix)]
#[test]
fn opened_backend_identity_rejects_snapshot_to_open_replacement() {
    let dir = tempfile::tempdir().unwrap();
    let main = dir.path().join("main.db");
    let alias = dir.path().join("alias.db");
    let replacement = dir.path().join("replacement.db");
    for path in [&main, &replacement] {
        let conn = rusqlite::Connection::open(path).unwrap();
        conn.execute_batch("CREATE TABLE marker (id INTEGER)")
            .unwrap();
    }
    std::fs::hard_link(&main, &alias).unwrap();
    let original_identity = file_identity(&main).unwrap();
    let replacement_identity = file_identity(&replacement).unwrap();
    let mut config = duplicate_sqlite_path_config(&main);
    config.backends[1].path = Some(alias.clone());
    for backend in &mut config.backends {
        backend.read_only = true;
    }

    let mut opened_main = false;
    let error = open_effective_backends_with(
        &RuntimeConfig::default(),
        &config.backends,
        None,
        |cfg, max_readers, _policy| {
            if cfg.name == "main" {
                let staged = dir.path().join("staged-replacement.db");
                std::fs::hard_link(&replacement, &staged).unwrap();
                std::fs::rename(&staged, &main).unwrap();
                let backend = open_backend(cfg, max_readers)?;
                assert_eq!(
                    backend.pool().opened_file_identity_record(),
                    Some(replacement_identity)
                );
                opened_main = true;
                Ok(backend)
            } else {
                panic!("reject before looking up or opening the hard-link alias")
            }
        },
    )
    .err()
    .expect("the opened replacement must not inherit the old topology snapshot");
    assert!(opened_main);
    assert_eq!(file_identity(&main), Some(replacement_identity));
    assert_eq!(file_identity(&alias), Some(original_identity));
    assert!(error.to_string().contains("identity changed"), "{error}");
}

#[cfg(windows)]
#[test]
fn windows_backend_alias_snapshot_rejects_same_path_replacement() {
    let dir = tempfile::tempdir().unwrap();
    let main = dir.path().join("main.db");
    let alias = dir.path().join("alias.db");
    let replacement = dir.path().join("replacement.db");
    for path in [&main, &replacement] {
        let conn = rusqlite::Connection::open(path).unwrap();
        conn.execute_batch("CREATE TABLE marker (id INTEGER)")
            .unwrap();
    }
    std::fs::hard_link(&main, &alias).unwrap();
    let original_identity = file_identity(&main).unwrap();
    let replacement_identity = file_identity(&replacement).unwrap();
    assert_ne!(original_identity, replacement_identity);
    let mut config = duplicate_sqlite_path_config(&main);
    config.backends[1].path = Some(alias.clone());
    for backend in &mut config.backends {
        backend.read_only = true;
    }

    let mut opened_main = false;
    let error = open_effective_backends_with(
        &RuntimeConfig::default(),
        &config.backends,
        None,
        |cfg, max_readers, _policy| {
            if cfg.name == "main" {
                std::fs::remove_file(&main).unwrap();
                std::fs::hard_link(&replacement, &main).unwrap();
                let backend = open_backend(cfg, max_readers)?;
                assert_eq!(
                    backend.pool().opened_file_identity_record(),
                    Some(replacement_identity)
                );
                opened_main = true;
                Ok(backend)
            } else {
                panic!("reject before cached alias reuse")
            }
        },
    )
    .err()
    .expect("a read-only legacy database replacement must fail before alias routing");
    assert!(opened_main);
    assert_eq!(file_identity(&main), Some(replacement_identity));
    assert_eq!(file_identity(&alias), Some(original_identity));
    assert!(error.to_string().contains("identity changed"), "{error}");
}

#[cfg(unix)]
#[test]
fn opened_backend_identity_rejects_path_swap_after_sqlite_open() {
    let dir = tempfile::tempdir().unwrap();
    let main = dir.path().join("main.db");
    let alias = dir.path().join("alias.db");
    let replacement = dir.path().join("replacement.db");
    for path in [&main, &replacement] {
        let conn = rusqlite::Connection::open(path).unwrap();
        conn.execute_batch("CREATE TABLE marker (id INTEGER)")
            .unwrap();
    }
    std::fs::hard_link(&main, &alias).unwrap();
    let original_identity = file_identity(&main).unwrap();
    let replacement_identity = file_identity(&replacement).unwrap();
    let mut config = duplicate_sqlite_path_config(&main);
    config.backends[1].path = Some(alias.clone());
    for backend in &mut config.backends {
        backend.read_only = true;
    }

    let mut opened_main = false;
    let error = open_effective_backends_with(
        &RuntimeConfig::default(),
        &config.backends,
        None,
        |cfg, max_readers, _policy| {
            let backend = open_backend(cfg, max_readers)?;
            if cfg.name == "main" {
                assert_eq!(file_identity(&main), Some(original_identity));
                assert_eq!(
                    backend.pool().opened_file_identity_record(),
                    Some(original_identity)
                );
                opened_main = true;
                let staged = dir.path().join("staged-replacement.db");
                std::fs::hard_link(&replacement, &staged).unwrap();
                std::fs::rename(&staged, &main).unwrap();
            }
            Ok(backend)
        },
    )
    .err()
    .expect("the path replacement after SQLite open must fail before alias reuse");
    assert!(opened_main);
    assert_eq!(file_identity(&main), Some(replacement_identity));
    assert_eq!(file_identity(&alias), Some(original_identity));
    assert!(error.to_string().contains("identity changed"), "{error}");
}

#[cfg(unix)]
#[test]
fn cached_hard_link_alias_rechecks_path_before_reuse() {
    let dir = tempfile::tempdir().unwrap();
    let main = dir.path().join("main.db");
    let alias = dir.path().join("alias.db");
    let replacement = dir.path().join("replacement.db");
    for path in [&main, &replacement] {
        let conn = rusqlite::Connection::open(path).unwrap();
        conn.execute_batch("CREATE TABLE marker (id INTEGER)")
            .unwrap();
    }
    std::fs::hard_link(&main, &alias).unwrap();
    let original_identity = file_identity(&main).unwrap();
    let replacement_identity = file_identity(&replacement).unwrap();
    let mut config = duplicate_sqlite_path_config(&main);
    config.backends[1].path = Some(alias.clone());
    for backend in &mut config.backends {
        backend.read_only = true;
    }

    let mut opened_count = 0;
    let error = open_effective_backends_with(
        &RuntimeConfig::default(),
        &config.backends,
        None,
        |cfg, max_readers, _policy| {
            opened_count += 1;
            let backend = open_backend(cfg, max_readers)?;
            if cfg.name == "main" {
                let staged = dir.path().join("staged-alias.db");
                std::fs::hard_link(&replacement, &staged).unwrap();
                std::fs::rename(&staged, &alias).unwrap();
            }
            Ok(backend)
        },
    )
    .err()
    .expect("changed alias must not reuse the cached original backend");
    assert_eq!(opened_count, 1, "alias should reach the cache-reuse branch");
    assert_eq!(file_identity(&main), Some(original_identity));
    assert_eq!(file_identity(&alias), Some(replacement_identity));
    assert!(error.to_string().contains("before cached backend reuse"));
}

#[cfg(unix)]
#[test]
fn cached_symlink_alias_rechecks_configured_target_before_reuse() {
    use std::os::unix::fs::symlink;

    let dir = tempfile::tempdir().unwrap();
    let main = dir.path().join("main.db");
    let alias = dir.path().join("alias.db");
    let replacement = dir.path().join("replacement.db");
    for path in [&main, &replacement] {
        let conn = rusqlite::Connection::open(path).unwrap();
        conn.execute_batch("CREATE TABLE marker (id INTEGER)")
            .unwrap();
    }
    symlink(&main, &alias).unwrap();
    let original_identity = file_identity(&main).unwrap();
    let replacement_identity = file_identity(&replacement).unwrap();
    assert_ne!(original_identity, replacement_identity);
    let mut config = duplicate_sqlite_path_config(&main);
    config.backends[1].path = Some(alias.clone());
    for backend in &mut config.backends {
        backend.read_only = true;
    }

    let mut opened_count = 0;
    let error = open_effective_backends_with(
        &RuntimeConfig::default(),
        &config.backends,
        None,
        |cfg, max_readers, _policy| {
            opened_count += 1;
            let backend = open_backend(cfg, max_readers)?;
            if cfg.name == "main" {
                std::fs::remove_file(&alias).unwrap();
                symlink(&replacement, &alias).unwrap();
            }
            Ok(backend)
        },
    )
    .err()
    .expect("retargeted symlink must not reuse the cached original backend");
    assert_eq!(opened_count, 1, "alias should reach the cache-reuse branch");
    assert_eq!(file_identity(&main), Some(original_identity));
    assert_eq!(file_identity(&alias), Some(replacement_identity));
    let message = error.to_string();
    assert!(message.contains("before cached backend reuse"), "{message}");
    assert!(message.contains("configured_now="), "{message}");
}

#[cfg(unix)]
#[test]
fn opened_backend_rechecks_configured_symlink_target() {
    use std::os::unix::fs::symlink;

    let dir = tempfile::tempdir().unwrap();
    let main = dir.path().join("main.db");
    let alias = dir.path().join("alias.db");
    let replacement = dir.path().join("replacement.db");
    for path in [&main, &replacement] {
        let conn = rusqlite::Connection::open(path).unwrap();
        conn.execute_batch("CREATE TABLE marker (id INTEGER)")
            .unwrap();
    }
    symlink(&main, &alias).unwrap();
    let original_identity = file_identity(&main).unwrap();
    let replacement_identity = file_identity(&replacement).unwrap();
    assert_ne!(original_identity, replacement_identity);
    let mut config = duplicate_sqlite_path_config(&main);
    config.backends[0].path = Some(alias.clone());
    for backend in &mut config.backends {
        backend.read_only = true;
    }

    let mut opened_count = 0;
    let error = open_effective_backends_with(
        &RuntimeConfig::default(),
        &config.backends,
        None,
        |cfg, max_readers, _policy| {
            opened_count += 1;
            let backend = open_backend(cfg, max_readers)?;
            if cfg.name == "main" {
                std::fs::remove_file(&alias).unwrap();
                symlink(&replacement, &alias).unwrap();
            }
            Ok(backend)
        },
    )
    .err()
    .expect("retargeted configured path must fail before caching the opened backend");
    assert_eq!(opened_count, 1, "reject before opening the next backend");
    assert_eq!(file_identity(&main), Some(original_identity));
    assert_eq!(file_identity(&alias), Some(replacement_identity));
    let message = error.to_string();
    assert!(
        message.contains("between topology snapshot and SQLite open"),
        "{message}"
    );
    assert!(message.contains("configured_now="), "{message}");
}

/// Regression for #720: changing `HOME` after runtime-config resolution but
/// before multi-backend registry construction must not change the database
/// anchor used by the consistency guard.
#[tokio::test]
#[serial]
#[serial_test::serial(config_ledger)]
async fn multi_backend_boot_uses_anchor_captured_by_runtime_config() {
    if crate::test_isolation::rerun_with_private_home() {
        return;
    }

    let first_home = tempfile::tempdir().unwrap();
    let _home_guard = HomeGuard::redirect_to(first_home.path());
    let config_path = first_home.path().join("config.toml");
    std::fs::write(&config_path, "").expect("write empty config");
    let (base_cfg, db_anchor) = resolve_runtime_config_with_db_anchor(RuntimeConfigInputs {
        db: None,
        config: Some(&config_path),
        namespace: Namespace::parse("local").expect("namespace"),
        namespace_explicit: false,
        actor_explicit: false,
        no_embed: true,
        packs: Some(vec!["kg".to_string()]),
        brain_profile: None,
    })
    .expect("resolve runtime config before HOME changes");

    let db_dir = tempfile::tempdir().unwrap();
    let db_path = db_dir.path().join("shared.db");
    let khive_cfg = duplicate_sqlite_path_config(&db_path);

    let second_home = tempfile::tempdir().unwrap();
    std::env::set_var("HOME", second_home.path());
    let result =
        build_server_multi_backend_with_db_anchor(base_cfg, &khive_cfg, None, db_anchor.as_deref())
            .await;
    if let Err(error) = result {
        panic!(
            "multi-backend construction must retain the anchor captured by \
                 resolve_runtime_config instead of re-reading HOME: {error}"
        );
    }
}

/// Issue #553 sibling gap: `build_server_multi_backend` is reachable from
/// `build_server` -> `main.rs` whenever `[[backends]]` is non-empty (e.g.
/// exactly one declared backend, which still routes through `build_server`'s
/// "single-backend, zero-change path" in main.rs since that dispatch only
/// checks `backends.len() <= 1`, while `build_server` itself checks
/// `is_empty()`). Before this fix, `build_server_multi_backend` took no
/// db-override parameter at all, so `--db :memory:` / `KHIVE_DB=:memory:`
/// was silently discarded on this path exactly as issue #553 described.
/// Passing `Some(":memory:")` as `cli_db_override` must force every
/// declared backend in-memory for this invocation, and the declared sqlite
/// paths must never be created on disk.
#[tokio::test]
#[serial]
#[serial_test::serial(config_ledger)]
async fn memory_override_forces_all_backends_in_memory_and_never_creates_sqlite_file_via_build_server_multi_backend(
) {
    use khive_runtime::PackConfig;

    let dir = tempfile::tempdir().unwrap();
    let main_path = dir.path().join("main_should_never_be_created.db");
    let secondary_path = dir.path().join("secondary_should_never_be_created.db");

    let khive_cfg = KhiveConfig {
        backends: vec![
            BackendConfig {
                name: "main".to_string(),
                kind: BackendKind::Sqlite,
                path: Some(main_path.clone()),
                cache_mb: None,
                journal_mode: None,
                wal_ceiling_bytes: None,
                disk_reserve_bytes: None,
                disk_guard_deadline_ms: None,
                served_kinds: None,
                read_only: false,
            },
            BackendConfig {
                name: "secondary".to_string(),
                kind: BackendKind::Sqlite,
                path: Some(secondary_path.clone()),
                cache_mb: None,
                journal_mode: None,
                wal_ceiling_bytes: None,
                disk_reserve_bytes: None,
                disk_guard_deadline_ms: None,
                served_kinds: None,
                read_only: false,
            },
        ],
        packs: {
            let mut m = std::collections::HashMap::new();
            m.insert(
                "comm".to_string(),
                PackConfig {
                    backend: "secondary".to_string(),
                    verbs_disabled: Vec::new(),
                    no_embed: false,
                },
            );
            m
        },
        ..KhiveConfig::default()
    };

    let base_cfg = base_runtime_config_for_multi_backend();

    let result = build_server_multi_backend(base_cfg, &khive_cfg, Some(":memory:")).await;
    if let Err(ref e) = result {
        panic!(
            "--db :memory: override must force both declared sqlite backends \
                 in-memory and boot successfully; got: {e}"
        );
    }

    assert!(
        !main_path.exists(),
        "main backend's declared sqlite path must never be created on disk when \
             --db :memory: overrides it; found file at {main_path:?}"
    );
    assert!(
        !secondary_path.exists(),
        "secondary backend's declared sqlite path must never be created on disk \
             when --db :memory: overrides it; found file at {secondary_path:?}"
    );
}

/// Issue #553 sibling gap: a concrete `--db` path override combined with
/// declared `[[backends]]` is ambiguous (which of N declared backends
/// should it apply to?) and must fail loud on the `build_server_multi_backend`
/// path too, with a selectable-config remedy rather than silently
/// collapsing distinct backends onto one path.
#[tokio::test]
#[serial]
#[serial_test::serial(config_ledger)]
async fn concrete_db_override_with_backends_declared_is_rejected_via_build_server_multi_backend() {
    use khive_runtime::PackConfig;

    let khive_cfg = KhiveConfig {
        backends: vec![
            BackendConfig {
                name: "main".to_string(),
                kind: BackendKind::Memory,
                path: None,
                cache_mb: None,
                journal_mode: None,
                wal_ceiling_bytes: None,
                disk_reserve_bytes: None,
                disk_guard_deadline_ms: None,
                served_kinds: None,
                read_only: false,
            },
            BackendConfig {
                name: "secondary".to_string(),
                kind: BackendKind::Memory,
                path: None,
                cache_mb: None,
                journal_mode: None,
                wal_ceiling_bytes: None,
                disk_reserve_bytes: None,
                disk_guard_deadline_ms: None,
                served_kinds: None,
                read_only: false,
            },
        ],
        packs: {
            let mut m = std::collections::HashMap::new();
            m.insert(
                "comm".to_string(),
                PackConfig {
                    backend: "secondary".to_string(),
                    verbs_disabled: Vec::new(),
                    no_embed: false,
                },
            );
            m
        },
        ..KhiveConfig::default()
    };

    // `db_path` matches the concrete override passed below (the db-anchor
    // consistency guard requires this pairing) — the ambiguity rejection
    // this test exercises is a downstream check inside
    // `build_registry_for_multi_backend`, distinct from anchor drift.
    let base_cfg = RuntimeConfig {
        db_path: khive_runtime::resolve_db_anchor(Some("/tmp/some-explicit-override.db")),
        ..base_runtime_config_for_multi_backend()
    };

    let result =
        build_server_multi_backend(base_cfg, &khive_cfg, Some("/tmp/some-explicit-override.db"))
            .await;
    assert!(
        result.is_err(),
        "a concrete --db path override combined with declared [[backends]] must \
             be rejected as ambiguous"
    );
    if let Err(err) = result {
        let msg = err.to_string();
        assert!(
            msg.contains("./khive.toml")
                && msg.contains("<db-dir>/config.toml")
                && msg.contains("~/.khive/config.toml"),
            "remedy must name every searched config filename; got: {msg}"
        );
        assert!(
            msg.contains("--config <file>") && msg.contains("KHIVE_CONFIG"),
            "remedy must name the --config/KHIVE_CONFIG escape; got: {msg}"
        );
    }
}

// B-SHOULD-FIX-3 collision test lives in khive-runtime/src/pack.rs
// (apply_schema_plans_with_map_collision_is_an_error) because
// `VerbRegistryBuilder::register_boxed` is pub(crate) there.

/// B-SHOULD-FIX-4 (daemon staleness): `compute_config_id` must produce
/// different ids for two configs that differ only in pack→backend routing.
/// The empty-backends case must be byte-identical to the pre-change baseline.
#[test]
fn config_id_folds_backend_topology_when_non_empty() {
    use khive_runtime::{BackendId, KhiveConfig, Namespace, PackConfig, RuntimeConfig};

    let base_rt = RuntimeConfig {
        db_path: None,
        default_namespace: Namespace::parse("local").unwrap(),
        embedding_model: None,
        packs: vec!["kg".to_string(), "comm".to_string()],
        backend_id: BackendId::main(),
        ..RuntimeConfig::default()
    };

    // No backends — must be byte-identical to compute_config_id(base_rt, None).
    let id_no_backends = crate::server::compute_config_id(&base_rt, None);
    let id_empty_backends =
        crate::server::compute_config_id(&base_rt, Some(&KhiveConfig::default()));
    assert_eq!(
        id_no_backends, id_empty_backends,
        "empty-backends config_id must be byte-identical to None-config config_id"
    );

    // Two configs differing only in pack→backend assignment.
    let mut packs_a = std::collections::HashMap::new();
    packs_a.insert(
        "comm".to_string(),
        PackConfig {
            backend: "secondary".to_string(),
            verbs_disabled: Vec::new(),
            no_embed: false,
        },
    );

    let cfg_a = KhiveConfig {
        backends: vec![
            BackendConfig {
                name: "main".to_string(),
                kind: BackendKind::Memory,
                path: None,
                cache_mb: None,
                journal_mode: None,
                wal_ceiling_bytes: None,
                disk_reserve_bytes: None,
                disk_guard_deadline_ms: None,
                served_kinds: None,
                read_only: false,
            },
            BackendConfig {
                name: "secondary".to_string(),
                kind: BackendKind::Memory,
                path: None,
                cache_mb: None,
                journal_mode: None,
                wal_ceiling_bytes: None,
                disk_reserve_bytes: None,
                disk_guard_deadline_ms: None,
                served_kinds: None,
                read_only: false,
            },
        ],
        packs: packs_a,
        ..KhiveConfig::default()
    };

    // cfg_b: no pack assignments — comm falls back to main.
    let cfg_b = KhiveConfig {
        backends: cfg_a.backends.clone(),
        packs: std::collections::HashMap::new(),
        ..KhiveConfig::default()
    };

    let id_a = crate::server::compute_config_id(&base_rt, Some(&cfg_a));
    let id_b = crate::server::compute_config_id(&base_rt, Some(&cfg_b));

    assert_ne!(
        id_a, id_b,
        "configs differing only in pack→backend routing must produce different config_ids; \
             both produced: {id_a}"
    );
}

include!("serve_multi_backend_isolation_tests.rs");

// --- default_inbound_actor_from_env ---

#[cfg(feature = "channel-email")]
mod default_inbound_actor_tests {
    use super::*;

    const EMAIL_READER: &str = "lambda:email-reader";

    fn email_test_registry(runtime: KhiveRuntime) -> khive_runtime::VerbRegistry {
        let mut builder = khive_runtime::VerbRegistryBuilder::new();
        khive_runtime::PackRegistry::register_packs(
            &["kg".to_string(), "comm".to_string()],
            runtime.clone(),
            &mut builder,
        )
        .expect("register kg and comm through the factory path");
        builder.with_gate(runtime.config().gate.clone());
        builder.with_actor_id(runtime.config().actor_id.clone());
        builder.build().expect("build email comm registry")
    }

    async fn ingest_fresh_email(
        registry: &khive_runtime::VerbRegistry,
        external_id: &str,
        default_actor: &str,
    ) {
        registry
            .dispatch(
                "comm.ingest",
                serde_json::json!({
                    "namespace": "local",
                    "from": "email:sender@example.com",
                    "to": "email:mailbox@example.com",
                    "content": "fresh email",
                    "channel_kind": "email",
                    "external_id": external_id,
                    "default_inbound_actor": default_actor,
                }),
            )
            .await
            .expect("fresh email ingests");
    }

    async fn dispatch_as(
        registry: &khive_runtime::VerbRegistry,
        actor_id: Option<&str>,
        verb: &str,
        params: serde_json::Value,
    ) -> Result<serde_json::Value, khive_runtime::RuntimeError> {
        registry
            .dispatch_with_identity(
                verb,
                params,
                Some(khive_runtime::RequestIdentity {
                    namespace: "local".to_string(),
                    actor_id: actor_id.map(str::to_string),
                    ..Default::default()
                }),
            )
            .await
    }

    #[test]
    #[serial]
    fn default_inbound_actor_defaults_to_channel_email() {
        std::env::remove_var("KHIVE_EMAIL_DEFAULT_ACTOR");
        let actor = email_default_inbound_actor_from_env();
        assert_eq!(actor, "channel:email");
        for caller in [None, Some("  ")] {
            assert_ne!(
                actor,
                khive_runtime::resolve_actor(caller).id,
                "an unconfigured caller must never resolve to the email mailbox actor"
            );
        }
    }

    #[test]
    #[serial]
    fn default_inbound_actor_reads_env_var() {
        std::env::set_var("KHIVE_EMAIL_DEFAULT_ACTOR", "lambda:mybot");
        let actor = email_default_inbound_actor_from_env();
        std::env::remove_var("KHIVE_EMAIL_DEFAULT_ACTOR");
        assert_eq!(actor, "lambda:mybot");
    }

    #[test]
    #[serial]
    fn default_inbound_actor_ignores_blank_env_var() {
        std::env::set_var("KHIVE_EMAIL_DEFAULT_ACTOR", "  ");
        let actor = email_default_inbound_actor_from_env();
        std::env::remove_var("KHIVE_EMAIL_DEFAULT_ACTOR");
        assert_eq!(
            actor, "channel:email",
            "blank env var must use the channel actor"
        );
    }

    #[tokio::test]
    #[serial]
    async fn explicit_local_override_routes_fresh_email_to_local_inbox() {
        std::env::set_var("KHIVE_EMAIL_DEFAULT_ACTOR", "local");
        let default_actor = email_default_inbound_actor_from_env();
        std::env::remove_var("KHIVE_EMAIL_DEFAULT_ACTOR");
        assert_eq!(default_actor, "local");
        let runtime = KhiveRuntime::memory().expect("in-memory runtime");
        let registry = email_test_registry(runtime);
        ingest_fresh_email(&registry, "email-explicit-local", &default_actor).await;

        let inbox = registry
            .dispatch("comm.inbox", serde_json::json!({}))
            .await
            .expect("the default caller can read its inbox");
        let messages = inbox["messages"].as_array().expect("inbox messages");
        assert_eq!(
            messages.len(),
            1,
            "fresh email must be in the default inbox"
        );
        assert_eq!(messages[0]["content"], "fresh email");
        assert_eq!(messages[0]["properties"]["to_actor"], "local");
    }

    #[tokio::test]
    #[serial]
    async fn fresh_uncorrelated_email_defaults_to_channel_mailbox() {
        std::env::remove_var("KHIVE_EMAIL_DEFAULT_ACTOR");
        let default_actor = email_default_inbound_actor_from_env();
        assert_eq!(default_actor, "channel:email");
        assert_ne!(default_actor, khive_runtime::resolve_actor(None).id);

        let config: KhiveConfig = toml::from_str(&format!(
            "[actor]\nid = 'channel:email'\nmailbox_readers = ['{EMAIL_READER}']\n"
        ))
        .expect("valid serving actor configuration");
        config
            .validate()
            .expect("validate serving actor configuration");
        let runtime_config = runtime_config_from_khive_config(
            &config,
            RuntimeConfig {
                db_path: None,
                ..RuntimeConfig::no_embeddings()
            },
        );
        let runtime = KhiveRuntime::new(runtime_config).expect("configured runtime");
        let registry = email_test_registry(runtime);
        ingest_fresh_email(&registry, "email-default-channel", &default_actor).await;

        let inbox = dispatch_as(
            &registry,
            Some(EMAIL_READER),
            "comm.inbox",
            serde_json::json!({"mailbox_actor": "channel:email"}),
        )
        .await
        .expect("the configured reader can select the email mailbox");
        let messages = inbox["messages"].as_array().expect("inbox messages");
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0]["content"], "fresh email");
        assert_eq!(messages[0]["properties"]["to_actor"], "channel:email");

        let local = dispatch_as(&registry, None, "comm.inbox", serde_json::json!({}))
            .await
            .expect("the anonymous local caller can read its own inbox");
        assert!(
            local["messages"]
                .as_array()
                .expect("inbox messages")
                .is_empty(),
            "fresh email must not appear in the anonymous local inbox"
        );

        let denied = dispatch_as(
            &registry,
            None,
            "comm.inbox",
            serde_json::json!({"mailbox_actor": "channel:email"}),
        )
        .await
        .expect_err("the anonymous local caller has no delegated mailbox grant");
        assert!(matches!(
            denied,
            khive_runtime::RuntimeError::PermissionDenied {
                ref verb,
                ref reason,
                ..
            } if verb == "comm.inbox" && reason == "mailbox_read_not_granted"
        ));
    }

    #[tokio::test]
    #[serial]
    async fn email_sender_prefix_filters_fresh_ingest_from_local_sends() {
        std::env::set_var("KHIVE_EMAIL_DEFAULT_ACTOR", "local");
        let default_actor = email_default_inbound_actor_from_env();
        std::env::remove_var("KHIVE_EMAIL_DEFAULT_ACTOR");
        let runtime = KhiveRuntime::memory().expect("in-memory runtime");
        let registry = email_test_registry(runtime);
        ingest_fresh_email(&registry, "email-prefix-filter", &default_actor).await;
        registry
            .dispatch(
                "comm.send",
                serde_json::json!({"to": "local", "content": "local message"}),
            )
            .await
            .expect("the local caller can send its control message");

        let all = registry
            .dispatch("comm.inbox", serde_json::json!({"status": "all"}))
            .await
            .expect("read all local inbox messages");
        let all_messages = all["messages"].as_array().expect("inbox messages");
        assert_eq!(all_messages.len(), 2, "both messages must be present");
        assert!(all_messages.iter().any(|message| {
            message["content"] == "local message" && message["properties"]["from_actor"] == "local"
        }));

        let email = registry
            .dispatch(
                "comm.inbox",
                serde_json::json!({"status": "all", "from_prefix": "email:"}),
            )
            .await
            .expect("filter the inbox by email sender prefix");
        let email_messages = email["messages"].as_array().expect("filtered messages");
        assert_eq!(email_messages.len(), 1);
        assert_eq!(email_messages[0]["content"], "fresh email");
        assert!(email_messages[0]["properties"]["from_actor"]
            .as_str()
            .is_some_and(|actor| actor.starts_with("email:")));
    }

    #[tokio::test]
    async fn send_rejects_a_forged_from_actor_and_stores_the_caller_identity() {
        let mut config = RuntimeConfig {
            db_path: None,
            ..RuntimeConfig::no_embeddings()
        };
        config.actor_id = Some("lambda:sender".to_string());
        let runtime = KhiveRuntime::new(config).expect("sender runtime");
        let registry = email_test_registry(runtime);

        let forged = registry
            .dispatch(
                "comm.send",
                serde_json::json!({
                    "to": "lambda:recipient",
                    "content": "forged sender probe",
                    "from_actor": "email:forged@example.com",
                }),
            )
            .await
            .expect_err("from_actor is not a comm.send argument");
        assert!(forged.to_string().contains("unknown field `from_actor`"));

        registry
            .dispatch(
                "comm.send",
                serde_json::json!({
                    "to": "lambda:recipient",
                    "content": "caller attribution control",
                }),
            )
            .await
            .expect("valid send from the configured actor");
        let sent = registry
            .dispatch(
                "comm.inbox",
                serde_json::json!({"box": "sent", "fields": ["from_actor"]}),
            )
            .await
            .expect("read the caller's sent message");
        let messages = sent["messages"].as_array().expect("sent messages");
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0]["from_actor"], "lambda:sender");
    }

    #[test]
    fn email_shaped_actor_label_resolves_but_fails_toml_namespace_validation() {
        let label = "email:forged@example.com";
        let actor = khive_runtime::resolve_actor(Some(label));
        assert_eq!(actor.kind, "actor");
        assert_eq!(actor.id, label);

        let config: KhiveConfig = toml::from_str(&format!("[actor]\nid = '{label}'\n"))
            .expect("actor label parses as TOML text");
        let error = config
            .validate()
            .expect_err("actor.id must satisfy namespace validation")
            .to_string();
        assert!(error.contains("invalid character"), "{error}");
    }

    #[tokio::test]
    async fn comm_ingest_without_a_channel_capability_is_refused() {
        let runtime = KhiveRuntime::memory().expect("in-memory runtime");
        let mut builder = khive_runtime::VerbRegistryBuilder::new();
        builder.register(khive_pack_kg::KgPack::new(runtime.clone()));
        builder.register(khive_pack_comm::CommPack::new(runtime));
        let registry = builder.build().expect("build direct comm composition");

        let error = registry
            .dispatch(
                "comm.ingest",
                serde_json::json!({
                    "from": "email:sender@example.com",
                    "to": "email:mailbox@example.com",
                    "content": "fresh email",
                    "default_inbound_actor": "local",
                }),
            )
            .await
            .expect_err("a direct comm pack without the grant must refuse ingest");
        assert!(error
            .to_string()
            .contains("no channel-ingest capability grant"));
    }
}

#[cfg(feature = "channel-telegram")]
mod telegram_default_actor_routing_tests {
    use super::*;
    use async_trait::async_trait;
    use chrono::{DateTime, Utc};
    use khive_channel::{Channel, ChannelEnvelope, ChannelError};
    use khive_runtime::{KhiveRuntime, VerbRegistry, VerbRegistryBuilder};
    use std::sync::{Arc, Mutex};
    use tokio_util::sync::CancellationToken;

    struct OneMessageChannel {
        envelope: Mutex<Option<ChannelEnvelope>>,
        shutdown: CancellationToken,
    }

    #[async_trait]
    impl Channel for OneMessageChannel {
        fn kind(&self) -> &'static str {
            "telegram"
        }

        async fn send(&self, _envelope: ChannelEnvelope) -> Result<(), ChannelError> {
            Ok(())
        }

        async fn poll(&self, _since: DateTime<Utc>) -> Result<Vec<ChannelEnvelope>, ChannelError> {
            let envelope = self.envelope.lock().unwrap().take();
            if envelope.is_none() {
                self.shutdown.cancel();
            }
            Ok(envelope.into_iter().collect())
        }
    }

    impl TelegramPollChannel for OneMessageChannel {
        fn commit_offset(&self) {
            self.shutdown.cancel();
        }
    }

    fn registry_for_actor(actor: &str) -> VerbRegistry {
        let runtime = KhiveRuntime::memory().expect("in-memory runtime");
        let mut builder = VerbRegistryBuilder::new();
        builder.with_actor_id(Some(actor.to_string()));
        khive_runtime::PackRegistry::register_packs(
            &["kg".to_string(), "comm".to_string()],
            runtime,
            &mut builder,
        )
        .expect("register kg+comm through the factory path");
        builder.build().expect("registry builds")
    }

    async fn run_poll_once(default_actor: String, reader_actor: &str) -> serde_json::Value {
        let registry = registry_for_actor(reader_actor);
        let shutdown = CancellationToken::new();
        let channel = Arc::new(OneMessageChannel {
            envelope: Mutex::new(Some(
                ChannelEnvelope::new(
                    "telegram:maintainer",
                    "telegram:bot",
                    "telegram routing check",
                )
                .with_external_id("telegram-routing-check"),
            )),
            shutdown: shutdown.clone(),
        });

        let channels = isolated_test_registry(channel.clone());
        telegram_poll_loop_registered(
            channel,
            channels,
            registry.clone(),
            "local".to_string(),
            default_actor,
            shutdown,
        )
        .await;

        registry
            .dispatch("comm.inbox", serde_json::json!({"status": "all"}))
            .await
            .expect("inbox query succeeds")
    }

    #[tokio::test]
    #[serial]
    async fn telegram_poll_loop_keeps_default_message_out_of_local_inbox() {
        std::env::remove_var("KHIVE_TELEGRAM_DEFAULT_ACTOR");
        std::env::remove_var("KHIVE_EMAIL_DEFAULT_ACTOR");
        let actor = default_inbound_actor_from_env("KHIVE_TELEGRAM_DEFAULT_ACTOR", "telegram:bot");
        assert_eq!(actor, "telegram:bot");
        let local_inbox = run_poll_once(actor.clone(), "local").await;
        assert!(
            local_inbox["messages"]
                .as_array()
                .expect("messages array")
                .is_empty(),
            "anonymous local inbox must not see an uncorrelated Telegram message"
        );
        let inbox = run_poll_once(actor, "telegram:bot").await;
        let messages = inbox["messages"].as_array().expect("messages array");
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0]["content"], "telegram routing check");
        assert_eq!(
            messages[0]["properties"]["to_actor"], "telegram:bot",
            "the default route must be stored on the ingested message"
        );
    }

    #[tokio::test]
    #[serial]
    async fn telegram_poll_loop_delivers_uncorrelated_message_to_configured_actor_inbox() {
        std::env::remove_var("KHIVE_EMAIL_DEFAULT_ACTOR");
        std::env::set_var("KHIVE_TELEGRAM_DEFAULT_ACTOR", "telegram:receiver");
        let actor = default_inbound_actor_from_env("KHIVE_TELEGRAM_DEFAULT_ACTOR", "telegram:bot");
        let inbox = run_poll_once(actor, "telegram:receiver").await;
        let messages = inbox["messages"].as_array().expect("messages array");
        std::env::remove_var("KHIVE_TELEGRAM_DEFAULT_ACTOR");

        assert!(
            messages
                .iter()
                .any(|message| message["content"] == "telegram routing check"),
            "configured actor inbox must list the uncorrelated Telegram message; got {messages:?}"
        );
        assert_eq!(
            messages[0]["properties"]["to_actor"], "telegram:receiver",
            "the configured route must be stored on the ingested message"
        );
    }

    #[test]
    #[serial]
    fn telegram_default_actor_ignores_blank_env_var() {
        std::env::set_var("KHIVE_TELEGRAM_DEFAULT_ACTOR", "  ");
        let actor = default_inbound_actor_from_env("KHIVE_TELEGRAM_DEFAULT_ACTOR", "telegram:bot");
        std::env::remove_var("KHIVE_TELEGRAM_DEFAULT_ACTOR");
        assert_eq!(actor, "telegram:bot", "blank env var must remain isolated");
    }
}

// --- ingest_namespace_from_env (Fix 4: namespace env var) ---

#[cfg(feature = "channel-email")]
mod ingest_ns_tests {
    use super::*;

    #[test]
    #[serial]
    fn ingest_namespace_defaults_to_local() {
        std::env::remove_var("KHIVE_EMAIL_INGEST_NAMESPACE");
        assert_eq!(ingest_namespace_from_env(), "local");
    }

    #[test]
    #[serial]
    fn ingest_namespace_reads_env_var() {
        std::env::set_var("KHIVE_EMAIL_INGEST_NAMESPACE", "lambda:mybot");
        let ns = ingest_namespace_from_env();
        std::env::remove_var("KHIVE_EMAIL_INGEST_NAMESPACE");
        assert_eq!(ns, "lambda:mybot");
    }

    #[test]
    #[serial]
    fn ingest_namespace_ignores_blank_env_var() {
        std::env::set_var("KHIVE_EMAIL_INGEST_NAMESPACE", "  ");
        let ns = ingest_namespace_from_env();
        std::env::remove_var("KHIVE_EMAIL_INGEST_NAMESPACE");
        assert_eq!(ns, "local", "blank env var must fall back to default");
    }

    #[test]
    fn preflight_fails_on_invalid_namespace_string() {
        let registry = khive_runtime::VerbRegistryBuilder::new()
            .build()
            .expect("build empty registry");
        // An empty string is not a valid namespace; parse must fail.
        assert!(
            !preflight_ingest_namespace("", &registry),
            "preflight must return false for an invalid namespace string"
        );
    }

    #[test]
    fn preflight_fails_when_gate_denies_namespace() {
        use khive_runtime::{Gate, GateDecision, GateError, GateRequest};
        use std::fmt;

        #[derive(Debug)]
        struct AlwaysDenyGate;
        impl fmt::Display for AlwaysDenyGate {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "AlwaysDenyGate")
            }
        }
        impl Gate for AlwaysDenyGate {
            fn check(&self, _req: &GateRequest) -> Result<GateDecision, GateError> {
                Ok(GateDecision::deny("test: always deny"))
            }
        }

        let mut builder = khive_runtime::VerbRegistryBuilder::new();
        builder.with_gate(std::sync::Arc::new(AlwaysDenyGate));
        let registry = builder.build().expect("build registry with deny gate");
        assert!(
            !preflight_ingest_namespace("local", &registry),
            "preflight must return false when the gate denies the namespace"
        );
    }

    #[test]
    fn preflight_succeeds_with_allow_gate_and_valid_namespace() {
        let registry = khive_runtime::VerbRegistryBuilder::new()
            .build()
            .expect("build registry with default allow-all gate");
        assert!(
            preflight_ingest_namespace("local", &registry),
            "preflight must return true for a valid namespace when the gate allows"
        );
    }

    // --- spawn-seam tests: verify the loop is NOT started on preflight failure ---

    #[test]
    fn spawn_not_called_when_gate_denies() {
        use khive_runtime::{Gate, GateDecision, GateError, GateRequest};
        use std::fmt;

        #[derive(Debug)]
        struct AlwaysDenyGate2;
        impl fmt::Display for AlwaysDenyGate2 {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "AlwaysDenyGate2")
            }
        }
        impl Gate for AlwaysDenyGate2 {
            fn check(&self, _req: &GateRequest) -> Result<GateDecision, GateError> {
                Ok(GateDecision::deny("spawn seam test: always deny"))
            }
        }

        let mut builder = khive_runtime::VerbRegistryBuilder::new();
        builder.with_gate(std::sync::Arc::new(AlwaysDenyGate2));
        let registry = builder.build().expect("build registry with deny gate");

        let mut spawn_count = 0usize;
        let authorized = run_if_authorized("local", &registry, || {
            spawn_count += 1;
        });

        assert!(
            !authorized,
            "run_if_authorized must return false when gate denies"
        );
        assert_eq!(
            spawn_count, 0,
            "spawn must not be called when preflight fails"
        );
    }

    #[test]
    fn spawn_not_called_when_namespace_invalid() {
        let registry = khive_runtime::VerbRegistryBuilder::new()
            .build()
            .expect("build empty registry");

        let mut spawn_count = 0usize;
        let authorized = run_if_authorized("", &registry, || {
            spawn_count += 1;
        });

        assert!(
            !authorized,
            "run_if_authorized must return false for invalid namespace"
        );
        assert_eq!(
            spawn_count, 0,
            "spawn must not be called when namespace is invalid"
        );
    }
}

#[cfg(feature = "channel-email")]
mod channel_ingest_disposition_tests {
    use super::*;
    use khive_runtime::ChannelIngestFailureClass;
    use std::collections::HashMap;

    #[tokio::test]
    async fn quarantine_storage_preflight_rejects_a_missing_blob_pack() {
        let registry = khive_runtime::VerbRegistryBuilder::new()
            .build()
            .expect("empty registry builds");
        let error = ensure_channel_quarantine_storage(&registry)
            .await
            .expect_err("channel polling must fail closed without blob storage");
        assert!(matches!(
            error,
            khive_runtime::RuntimeError::Unconfigured(_)
        ));
    }

    #[test]
    fn unknown_failure_holds_four_attempts_then_quarantines_on_five() {
        let mut attempts = HashMap::new();
        let classification = ChannelIngestFailureClass::Unknown {
            reason: "InvalidInput",
        };

        for expected_attempt in 1..HOLD_QUARANTINE_THRESHOLD {
            assert_eq!(
                channel_ingest_disposition(
                    classification,
                    "email",
                    Some("imap:h:1:7"),
                    &mut attempts,
                ),
                ChannelIngestDisposition::Hold {
                    attempt: Some(expected_attempt),
                }
            );
        }
        assert_eq!(
            channel_ingest_disposition(classification, "email", Some("imap:h:1:7"), &mut attempts,),
            ChannelIngestDisposition::Quarantine,
            "the fifth unknown failure must close the retry livelock"
        );
    }

    #[test]
    fn retryable_failure_holds_fifty_nine_attempts_then_quarantines_on_sixty() {
        let mut attempts = HashMap::new();
        let classification = ChannelIngestFailureClass::Retryable { reason: "Storage" };

        for expected_attempt in 1..RETRYABLE_HOLD_QUARANTINE_THRESHOLD {
            assert_eq!(
                channel_ingest_disposition(
                    classification,
                    "email",
                    Some("imap:h:1:8"),
                    &mut attempts,
                ),
                ChannelIngestDisposition::Hold {
                    attempt: Some(expected_attempt),
                },
                "a busy store must not quarantine before its longer bound"
            );
        }
        assert_eq!(
            channel_ingest_disposition(classification, "email", Some("imap:h:1:8"), &mut attempts),
            ChannelIngestDisposition::Quarantine,
            "the sixtieth retryable failure must release the page"
        );
    }

    #[test]
    fn permanent_failure_quarantines_immediately_without_counting() {
        let mut attempts = HashMap::new();
        assert_eq!(
            channel_ingest_disposition(
                ChannelIngestFailureClass::Permanent {
                    reason: "SecretDetected",
                },
                "email",
                Some("imap:h:1:9"),
                &mut attempts,
            ),
            ChannelIngestDisposition::Quarantine
        );
        assert!(
            attempts.is_empty(),
            "permanent failures do not consume a hold budget"
        );
    }

    /// Every hold cause shares one count per message, so holds for a cause
    /// other than an ingest refusal bring the ingest bound closer.
    #[test]
    fn hold_causes_share_one_count_per_message() {
        let mut attempts = HashMap::new();
        for expected in 1..=3u8 {
            assert_eq!(
                record_channel_hold("email", Some("imap:h:1:10"), &mut attempts),
                Some(expected)
            );
        }
        let classification = ChannelIngestFailureClass::Unknown {
            reason: "InvalidInput",
        };
        assert_eq!(
            channel_ingest_disposition(classification, "email", Some("imap:h:1:10"), &mut attempts),
            ChannelIngestDisposition::Hold { attempt: Some(4) }
        );
        assert_eq!(
            channel_ingest_disposition(classification, "email", Some("imap:h:1:10"), &mut attempts),
            ChannelIngestDisposition::Quarantine,
            "three earlier holds plus two ingest refusals reach the bound of five"
        );
        assert_eq!(
            record_channel_hold("email", None, &mut attempts),
            None,
            "a message without an external id cannot be counted"
        );
    }

    /// The classification names only the error variant ("InvalidInput"); the
    /// operator needs the refusal itself to tell one cause from another. Both
    /// warn lines a failed ingest can produce must carry it.
    #[tokio::test]
    async fn ingest_failure_warnings_carry_the_ingest_error_text() {
        use std::sync::{Arc, Mutex};

        #[derive(Clone, Default)]
        struct CapturedLog(Arc<Mutex<Vec<u8>>>);
        impl std::io::Write for CapturedLog {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for CapturedLog {
            type Writer = CapturedLog;
            fn make_writer(&'a self) -> Self::Writer {
                self.clone()
            }
        }

        let log = CapturedLog::default();
        let _guard = tracing::subscriber::set_default(
            tracing_subscriber::fmt()
                .with_writer(log.clone())
                .with_ansi(false)
                .without_time()
                .finish(),
        );
        // An empty registry has no blob or comm verbs, so the quarantine
        // attempt on the last call fails and reaches the second warn line.
        let registry = khive_runtime::VerbRegistryBuilder::new()
            .build()
            .expect("empty registry builds");
        let envelope = khive_channel::ChannelEnvelope::new(
            "email:sender@example.com",
            "email:owner@example.com",
            "body",
        )
        .with_external_id("imap:h:1:11");
        let error =
            khive_runtime::RuntimeError::InvalidInput("ingest refusal marker 5f2c".to_string());
        assert!(matches!(
            error.channel_ingest_failure_class(),
            ChannelIngestFailureClass::Unknown { .. }
        ));

        let mut attempts = HashMap::new();
        for _ in 0..HOLD_QUARANTINE_THRESHOLD {
            let outcome = handle_channel_ingest_failure(
                &registry,
                "local",
                ("email", "owner@example.com"),
                None,
                &envelope,
                &error,
                &mut attempts,
                None,
            )
            .await;
            assert_eq!(
                outcome,
                ChannelIngestFailureOutcome::Held,
                "no call may report the message released"
            );
        }

        let text = String::from_utf8(log.0.lock().unwrap().clone()).unwrap();
        let holds: Vec<&str> = text
            .lines()
            .filter(|line| line.contains("comm.ingest failed; holding channel progress"))
            .collect();
        let quarantine_failed: Vec<&str> = text
            .lines()
            .filter(|line| line.contains("channel quarantine failed; holding progress for retry"))
            .collect();
        assert_eq!(
            holds.len(),
            usize::from(HOLD_QUARANTINE_THRESHOLD - 1),
            "{text}"
        );
        assert_eq!(quarantine_failed.len(), 1, "{text}");
        for line in holds.iter().chain(&quarantine_failed) {
            assert!(
                line.contains("ingest_error=invalid input: ingest refusal marker 5f2c"),
                "{line}"
            );
        }
    }
}

// --- log_eligible_poll_failure: edge-triggered warn ---

#[cfg(feature = "channel-email")]
mod eligible_poll_failure_log_tests {
    use super::*;
    use khive_channel::ChannelError;
    use khive_channel_email::BackoffTick;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;
    use tracing::field::{Field, Visit};

    #[derive(Clone, Debug, Default)]
    struct CapturedEvent {
        level: Option<tracing::Level>,
        message: Option<String>,
        reason: Option<String>,
    }

    #[derive(Default)]
    struct CapturedEventVisitor {
        message: Option<String>,
        reason: Option<String>,
    }

    impl Visit for CapturedEventVisitor {
        fn record_str(&mut self, field: &Field, value: &str) {
            match field.name() {
                "message" => self.message = Some(value.to_string()),
                "reason" => self.reason = Some(value.to_string()),
                _ => {}
            }
        }
        fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
            if matches!(field.name(), "message" | "reason") {
                let formatted = format!("{value:?}");
                let value = formatted
                    .trim_start_matches('"')
                    .trim_end_matches('"')
                    .to_string();
                match field.name() {
                    "message" => self.message = Some(value),
                    "reason" => self.reason = Some(value),
                    _ => {}
                }
            }
        }
    }

    /// Minimal `tracing::Subscriber` capturing (level, message) pairs into
    /// a thread-local vec, installed via `tracing::subscriber::with_default`.
    /// Mirrors `khive-db/src/checkpoint.rs`'s `CaptureSubscriber` (same
    /// ADR-091 `crossing_warn` test discipline: prove the log fires on
    /// the escalation edge and stays silent on a same-step repeat).
    struct CaptureSubscriber {
        events: Arc<Mutex<Vec<CapturedEvent>>>,
    }

    impl tracing::Subscriber for CaptureSubscriber {
        fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
            true
        }
        fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
            tracing::span::Id::from_u64(1)
        }
        fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
        fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
        fn event(&self, event: &tracing::Event<'_>) {
            let mut visitor = CapturedEventVisitor::default();
            event.record(&mut visitor);
            self.events.lock().unwrap().push(CapturedEvent {
                level: Some(*event.metadata().level()),
                message: visitor.message,
                reason: visitor.reason,
            });
        }
        fn enter(&self, _: &tracing::span::Id) {}
        fn exit(&self, _: &tracing::span::Id) {}
    }

    fn tick(should_warn: bool, attempt: u32) -> BackoffTick {
        BackoffTick {
            delay: Duration::from_secs(10),
            step: Duration::from_secs(10),
            attempt,
            should_warn,
        }
    }

    #[test]
    fn escalation_edge_logs_warn_not_debug() {
        let buffer = Arc::new(Mutex::new(Vec::new()));
        let subscriber = CaptureSubscriber {
            events: Arc::clone(&buffer),
        };
        let err = ChannelError::Transport("boom".into());

        tracing::subscriber::with_default(subscriber, || {
            log_eligible_poll_failure("email", &err, &tick(true, 1));
        });

        let events = buffer.lock().unwrap();
        assert_eq!(
            events.len(),
            1,
            "expected exactly one log event, got {events:?}"
        );
        assert_eq!(events[0].level, Some(tracing::Level::WARN));
    }

    #[test]
    fn same_step_repeat_logs_debug_not_warn() {
        let buffer = Arc::new(Mutex::new(Vec::new()));
        let subscriber = CaptureSubscriber {
            events: Arc::clone(&buffer),
        };
        let err = ChannelError::Transport("boom".into());

        tracing::subscriber::with_default(subscriber, || {
            log_eligible_poll_failure("email", &err, &tick(false, 2));
        });

        let events = buffer.lock().unwrap();
        assert_eq!(
            events.len(),
            1,
            "expected exactly one log event, got {events:?}"
        );
        assert_eq!(events[0].level, Some(tracing::Level::DEBUG));
    }

    #[test]
    fn sustained_capped_pressure_produces_exactly_one_warn() {
        // Simulate one escalation edge followed by several repeats at the
        // same (capped) step, as the poll loop would emit them across
        // consecutive ticks, reproducing the "riding the cap" scenario
        // that previously spammed a WARN per retry.
        let buffer = Arc::new(Mutex::new(Vec::new()));
        let subscriber = CaptureSubscriber {
            events: Arc::clone(&buffer),
        };
        let err = ChannelError::Auth("authenticated but not connected".into());

        tracing::subscriber::with_default(subscriber, || {
            log_eligible_poll_failure("email", &err, &tick(true, 8)); // escalation edge
            for attempt in 9..=15 {
                log_eligible_poll_failure("email", &err, &tick(false, attempt));
                // repeats at cap
            }
        });

        let events = buffer.lock().unwrap();
        let warn_count = events
            .iter()
            .filter(|e| e.level == Some(tracing::Level::WARN))
            .count();
        let debug_count = events
            .iter()
            .filter(|e| e.level == Some(tracing::Level::DEBUG))
            .count();
        assert_eq!(
            warn_count, 1,
            "exactly one WARN expected across the whole sequence, got {warn_count} in {events:?}"
        );
        assert_eq!(
            debug_count, 7,
            "the 7 same-step repeats must log at debug, not warn"
        );
    }

    #[test]
    fn warn_message_contains_error_text() {
        let buffer = Arc::new(Mutex::new(Vec::new()));
        let subscriber = CaptureSubscriber {
            events: Arc::clone(&buffer),
        };
        let err = ChannelError::Auth("IMAP LOGIN failed: slot exhausted".into());

        tracing::subscriber::with_default(subscriber, || {
            log_eligible_poll_failure("email", &err, &tick(true, 1));
        });

        let events = buffer.lock().unwrap();
        let message = events[0].message.as_deref().unwrap_or_default();
        assert!(
            message.contains("slot exhausted"),
            "escalation warn must carry the underlying error text, got: {message}"
        );
    }

    #[test]
    fn quarantine_warn_names_typed_reason() {
        let buffer = Arc::new(Mutex::new(Vec::new()));
        let subscriber = CaptureSubscriber {
            events: Arc::clone(&buffer),
        };

        tracing::subscriber::with_default(subscriber, || {
            log_channel_quarantine(
                "email",
                khive_runtime::ChannelIngestFailureClass::Permanent {
                    reason: "SecretDetected",
                },
                "imap:h:11:7",
            );
        });

        let events = buffer.lock().unwrap();
        assert_eq!(events.len(), 1, "quarantine must emit exactly one event");
        assert_eq!(events[0].level, Some(tracing::Level::WARN));
        assert_eq!(
            events[0].reason.as_deref(),
            Some("SecretDetected"),
            "quarantine WARN must name the typed refusal variant"
        );
    }
}

// --- should_warn_unattributed predicate ---

fn packs(names: &[&str]) -> Vec<String> {
    names.iter().map(|s| s.to_string()).collect()
}

#[test]
fn warn_when_actor_is_none_and_comm_loaded() {
    assert!(should_warn_unattributed(None, &packs(&["kg", "comm"])));
}

#[test]
fn warn_when_actor_is_local_and_comm_loaded() {
    assert!(should_warn_unattributed(
        Some("local"),
        &packs(&["kg", "comm"])
    ));
}

#[test]
fn no_warn_when_actor_is_configured() {
    assert!(!should_warn_unattributed(
        Some("lambda:khive"),
        &packs(&["kg", "comm"])
    ));
}

#[test]
fn no_warn_when_comm_not_loaded() {
    assert!(!should_warn_unattributed(Some("local"), &packs(&["kg"])));
}

#[test]
fn no_warn_when_actor_none_and_no_comm() {
    assert!(!should_warn_unattributed(None, &packs(&["kg", "memory"])));
}

// --- is_strict_actor_mode predicate ---
// All three tests mutate the process-global KHIVE_REQUIRE_ATTRIBUTED_ACTOR;
// #[serial] prevents races under parallel test execution.

#[test]
#[serial]
fn strict_mode_off_by_default() {
    let prev = std::env::var("KHIVE_REQUIRE_ATTRIBUTED_ACTOR").ok();
    std::env::remove_var("KHIVE_REQUIRE_ATTRIBUTED_ACTOR");
    assert!(
        !is_strict_actor_mode(),
        "strict mode must be OFF when KHIVE_REQUIRE_ATTRIBUTED_ACTOR is unset"
    );
    if let Some(v) = prev {
        std::env::set_var("KHIVE_REQUIRE_ATTRIBUTED_ACTOR", v);
    }
}

#[test]
#[serial]
fn strict_mode_on_when_env_var_is_1() {
    let prev = std::env::var("KHIVE_REQUIRE_ATTRIBUTED_ACTOR").ok();
    std::env::set_var("KHIVE_REQUIRE_ATTRIBUTED_ACTOR", "1");
    assert!(
        is_strict_actor_mode(),
        "strict mode must be ON when KHIVE_REQUIRE_ATTRIBUTED_ACTOR=1"
    );
    match prev {
        Some(v) => std::env::set_var("KHIVE_REQUIRE_ATTRIBUTED_ACTOR", v),
        None => std::env::remove_var("KHIVE_REQUIRE_ATTRIBUTED_ACTOR"),
    }
}

#[test]
#[serial]
fn strict_mode_off_when_env_var_is_not_1() {
    let prev = std::env::var("KHIVE_REQUIRE_ATTRIBUTED_ACTOR").ok();
    std::env::set_var("KHIVE_REQUIRE_ATTRIBUTED_ACTOR", "0");
    assert!(
        !is_strict_actor_mode(),
        "strict mode must be OFF when KHIVE_REQUIRE_ATTRIBUTED_ACTOR=0"
    );
    match prev {
        Some(v) => std::env::set_var("KHIVE_REQUIRE_ATTRIBUTED_ACTOR", v),
        None => std::env::remove_var("KHIVE_REQUIRE_ATTRIBUTED_ACTOR"),
    }
}

// --- enforce_strict_actor_mode: shared seam regression tests ---
// These cover the enforcement seam itself (regression guard).

#[test]
#[serial]
fn enforce_strict_actor_mode_returns_err_when_strict_and_no_actor() {
    // Strict mode ON + no actor + comm pack = Err.
    let prev = std::env::var("KHIVE_REQUIRE_ATTRIBUTED_ACTOR").ok();
    std::env::set_var("KHIVE_REQUIRE_ATTRIBUTED_ACTOR", "1");
    let result = enforce_strict_actor_mode(None, &packs(&["kg", "comm", "memory"]), false);
    match prev {
        Some(v) => std::env::set_var("KHIVE_REQUIRE_ATTRIBUTED_ACTOR", v),
        None => std::env::remove_var("KHIVE_REQUIRE_ATTRIBUTED_ACTOR"),
    }
    assert!(
        result.is_err(),
        "enforce_strict_actor_mode must return Err when strict mode is ON \
             and no actor is configured (comm pack loaded)"
    );
    let msg = result.unwrap_err().to_string();
    assert!(
        msg.contains("KHIVE_REQUIRE_ATTRIBUTED_ACTOR"),
        "error message must name the env var; got: {msg}"
    );
    assert!(
        msg.contains("KHIVE_ACTOR"),
        "error message must name the remedy; got: {msg}"
    );
}

#[test]
#[serial]
fn enforce_strict_actor_mode_ok_when_strict_and_actor_configured() {
    // Strict mode ON + proper actor = Ok (comm pack present is irrelevant).
    let prev = std::env::var("KHIVE_REQUIRE_ATTRIBUTED_ACTOR").ok();
    std::env::set_var("KHIVE_REQUIRE_ATTRIBUTED_ACTOR", "1");
    let result = enforce_strict_actor_mode(Some("lambda:tenant-x"), &packs(&["kg", "comm"]), false);
    match prev {
        Some(v) => std::env::set_var("KHIVE_REQUIRE_ATTRIBUTED_ACTOR", v),
        None => std::env::remove_var("KHIVE_REQUIRE_ATTRIBUTED_ACTOR"),
    }
    assert!(
        result.is_ok(),
        "enforce_strict_actor_mode must return Ok when actor is properly configured"
    );
}

#[test]
#[serial]
fn enforce_strict_actor_mode_ok_when_strict_off_and_no_actor() {
    // Strict mode OFF + no actor = Ok (the DEFAULT / OSS path must be unchanged).
    // This is the most critical regression guard: ensure the default-off path
    // never fires the guard.
    let prev = std::env::var("KHIVE_REQUIRE_ATTRIBUTED_ACTOR").ok();
    std::env::remove_var("KHIVE_REQUIRE_ATTRIBUTED_ACTOR");
    let result = enforce_strict_actor_mode(None, &packs(&["kg", "comm", "memory"]), false);
    match prev {
        Some(v) => std::env::set_var("KHIVE_REQUIRE_ATTRIBUTED_ACTOR", v),
        None => std::env::remove_var("KHIVE_REQUIRE_ATTRIBUTED_ACTOR"),
    }
    assert!(
        result.is_ok(),
        "enforce_strict_actor_mode must return Ok when strict mode is OFF \
             (default OSS path must be completely unchanged)"
    );
}

#[test]
#[serial]
fn enforce_strict_actor_mode_ok_when_strict_on_but_no_comm_pack() {
    // Strict mode ON but comm pack not loaded = Ok (no risk of party-line).
    let prev = std::env::var("KHIVE_REQUIRE_ATTRIBUTED_ACTOR").ok();
    std::env::set_var("KHIVE_REQUIRE_ATTRIBUTED_ACTOR", "1");
    let result = enforce_strict_actor_mode(None, &packs(&["kg", "memory"]), false);
    match prev {
        Some(v) => std::env::set_var("KHIVE_REQUIRE_ATTRIBUTED_ACTOR", v),
        None => std::env::remove_var("KHIVE_REQUIRE_ATTRIBUTED_ACTOR"),
    }
    assert!(
        result.is_ok(),
        "enforce_strict_actor_mode must return Ok when comm pack is not loaded \
             (no party-line risk even without actor)"
    );
}

// --- enforce_strict_actor_mode: `[actor] require_attributed` ---

fn with_strict_env_unset<T>(f: impl FnOnce() -> T) -> T {
    let prev = std::env::var("KHIVE_REQUIRE_ATTRIBUTED_ACTOR").ok();
    std::env::remove_var("KHIVE_REQUIRE_ATTRIBUTED_ACTOR");
    let out = f();
    if let Some(v) = prev {
        std::env::set_var("KHIVE_REQUIRE_ATTRIBUTED_ACTOR", v);
    }
    out
}

#[test]
#[serial]
fn config_require_attributed_refuses_without_actor_when_env_is_unset() {
    let result =
        with_strict_env_unset(|| enforce_strict_actor_mode(None, &packs(&["kg", "comm"]), true));
    let msg = result
        .expect_err("[actor] require_attributed must refuse an unattributed comm caller")
        .to_string();
    assert!(
        msg.contains("[actor] require_attributed = true"),
        "error message must name the config key; got: {msg}"
    );
    assert!(
        !msg.contains("KHIVE_REQUIRE_ATTRIBUTED_ACTOR"),
        "error message must not blame an env flag that is unset; got: {msg}"
    );
}

#[test]
#[serial]
fn config_require_attributed_refuses_the_local_actor() {
    let result = with_strict_env_unset(|| {
        enforce_strict_actor_mode(Some("local"), &packs(&["kg", "comm"]), true)
    });
    assert!(
        result.is_err(),
        "the shared local identity is unattributed and must be refused"
    );
}

#[test]
#[serial]
fn config_require_attributed_admits_a_named_actor() {
    let result = with_strict_env_unset(|| {
        enforce_strict_actor_mode(Some("lambda:tenant-x"), &packs(&["kg", "comm"]), true)
    });
    assert!(
        result.is_ok(),
        "a named actor satisfies strict mode: {result:?}"
    );
}

#[test]
#[serial]
fn config_require_attributed_admits_a_registry_without_comm() {
    let result =
        with_strict_env_unset(|| enforce_strict_actor_mode(None, &packs(&["kg", "memory"]), true));
    assert!(
        result.is_ok(),
        "strict mode only guards the comm pack: {result:?}"
    );
}

#[test]
#[serial]
fn env_and_config_together_name_both_sources() {
    let prev = std::env::var("KHIVE_REQUIRE_ATTRIBUTED_ACTOR").ok();
    std::env::set_var("KHIVE_REQUIRE_ATTRIBUTED_ACTOR", "1");
    let result = enforce_strict_actor_mode(None, &packs(&["comm"]), true);
    match prev {
        Some(v) => std::env::set_var("KHIVE_REQUIRE_ATTRIBUTED_ACTOR", v),
        None => std::env::remove_var("KHIVE_REQUIRE_ATTRIBUTED_ACTOR"),
    }
    let msg = result.expect_err("both sources on must refuse").to_string();
    assert!(
        msg.contains("KHIVE_REQUIRE_ATTRIBUTED_ACTOR=1") && msg.contains("require_attributed"),
        "error message must name both sources; got: {msg}"
    );
}

// --- build_server's returned schedule-tick runtime (ADR-106, PR #782) ---
//
// Before this fix, the daemon-resident tick (`schedule_tick_loop`)
// reconstructed its OWN `RuntimeConfig::default()` from raw `args.db` and
// an inferred namespace, discarding everything `build_server` resolves
// from `--config`/`[[backends]]`/`--actor`/`--pack`. These regressions
// exercise `build_server` itself (the exact function `run()` calls) and
// assert the runtime it hands back for the tick to drain against carries
// the SAME resolved db path, actor identity, and pack set the live
// server itself was built with — not a silently different one.
//
// All use `SeatEnv` (defined above, ADR-096 Fork 2 section) to isolate
// cwd/HOME so no ambient developer-machine `~/.khive/config.toml` or
// project `.khive/config.toml` can leak into the resolution, and clear
// every `KHIVE_*` env var these tests care about so a shell-level export
// in the test-runner's environment cannot silently change the resolved
// config out from under the assertion.

#[tokio::test]
#[serial]
#[serial_test::serial(config_ledger)]
async fn build_server_schedule_tick_uses_the_configured_backend_not_the_home_default() {
    if crate::test_isolation::rerun_with_private_home() {
        return;
    }

    let seat_dir = tempfile::tempdir().expect("seat tempdir");
    let _seat_env = SeatEnv::enter(seat_dir.path());
    std::env::remove_var("KHIVE_DB");
    std::env::remove_var("KHIVE_ACTOR");
    std::env::remove_var("KHIVE_PACKS");
    std::env::remove_var("KHIVE_REQUIRE_ATTRIBUTED_ACTOR");

    let configured_db = seat_dir.path().join("configured-schedule-backend.db");

    use clap::Parser;
    let args = Args::parse_from(["mcp", "--db", configured_db.to_str().expect("utf8 path")]);

    let (_server, schedule_rt) = build_server(&args)
        .await
        .expect("build_server must succeed");
    let rt = schedule_rt
        .expect("the default pack set includes \"schedule\" — a runtime must be returned");

    assert_eq!(
        rt.config().db_path.as_deref(),
        Some(configured_db.as_path()),
        "the tick's runtime must target the exact --db this daemon was configured with, \
             not RuntimeConfig::default()'s $HOME/.khive/khive.db fallback"
    );
}

#[tokio::test]
#[serial]
#[serial_test::serial(config_ledger)]
async fn build_server_schedule_tick_uses_the_configured_actor_identity() {
    if crate::test_isolation::rerun_with_private_home() {
        return;
    }

    let seat_dir = tempfile::tempdir().expect("seat tempdir");
    let _seat_env = SeatEnv::enter(seat_dir.path());
    std::env::remove_var("KHIVE_DB");
    std::env::remove_var("KHIVE_ACTOR");
    std::env::remove_var("KHIVE_PACKS");
    std::env::remove_var("KHIVE_REQUIRE_ATTRIBUTED_ACTOR");

    use clap::Parser;
    let args = Args::parse_from([
        "mcp",
        "--db",
        ":memory:",
        "--actor",
        "lambda:adr106-tick-actor",
    ]);

    let (_server, schedule_rt) = build_server(&args)
        .await
        .expect("build_server must succeed");
    let rt = schedule_rt.expect("schedule pack is loaded by default");

    assert_eq!(
        rt.config().actor_id.as_deref(),
        Some("lambda:adr106-tick-actor"),
        "the tick's runtime must carry the daemon's own resolved --actor identity, \
             not RuntimeConfig::default()'s unattributed actor_id=None"
    );
}

#[tokio::test]
#[serial]
#[serial_test::serial(config_ledger)]
async fn build_server_schedule_tick_is_none_when_schedule_pack_is_not_in_the_restricted_pack_set() {
    if crate::test_isolation::rerun_with_private_home() {
        return;
    }

    let seat_dir = tempfile::tempdir().expect("seat tempdir");
    let _seat_env = SeatEnv::enter(seat_dir.path());
    std::env::remove_var("KHIVE_DB");
    std::env::remove_var("KHIVE_ACTOR");
    std::env::remove_var("KHIVE_PACKS");
    std::env::remove_var("KHIVE_REQUIRE_ATTRIBUTED_ACTOR");

    use clap::Parser;
    // Restrict to a pack set that deliberately excludes "schedule".
    let args = Args::parse_from(["mcp", "--db", ":memory:", "--pack", "kg"]);

    let (_server, schedule_rt) = build_server(&args)
        .await
        .expect("build_server must succeed");
    assert!(
        schedule_rt.is_none(),
        "when the operator restricts --pack to exclude \"schedule\", the tick must have \
             nothing to drain against — never silently falling back to a runtime that can \
             dispatch through a pack the daemon was not configured to load"
    );
}

#[cfg(unix)]
#[tokio::test]
#[serial]
#[serial_test::serial(config_ledger)]
async fn default_read_only_server_omits_schedule_tick_and_warms_without_a_writer() {
    if crate::test_isolation::rerun_with_private_home() {
        return;
    }

    use std::os::unix::fs::PermissionsExt;

    let seat_dir = tempfile::tempdir().expect("seat tempdir");
    let _seat_env = SeatEnv::enter(seat_dir.path());
    std::env::remove_var("KHIVE_DB");
    std::env::remove_var("KHIVE_ACTOR");
    std::env::remove_var("KHIVE_PACKS");
    std::env::remove_var("KHIVE_REQUIRE_ATTRIBUTED_ACTOR");

    use clap::Parser;
    let db = seat_dir.path().join("read-only-schedule.db");
    let args = Args::parse_from(["mcp", "--db", db.to_str().expect("utf8 path"), "--no-embed"]);
    // A readable snapshot includes pack upgrades from writable startup,
    // not only the substrate migrations performed by KhiveRuntime::new.
    {
        let (_source_server, _source_schedule_rt) = build_server(&args)
            .await
            .expect("create snapshot with current default-pack schema");
    }
    let mut permissions = std::fs::metadata(&db).unwrap().permissions();
    permissions.set_mode(0o444);
    std::fs::set_permissions(&db, permissions).unwrap();
    freeze_snapshot_sidecars(&db);

    let (_server, schedule_rt) = build_server(&args)
        .await
        .expect("read-only server must build");
    assert!(
        schedule_rt.is_none(),
        "the default pack set must not return a writer-dependent ticker runtime for a snapshot"
    );

    // Read-only pools are intentionally omitted from `server.pool()` so
    // checkpoint ownership cannot see them. Build the same default pack
    // registry over a retained runtime clone to inspect its actual pool
    // while exercising the identical `warm_all` implementation.
    let runtime = KhiveRuntime::new_readonly(RuntimeConfig {
        db_path: Some(db),
        ..RuntimeConfig::no_embeddings()
    })
    .expect("retained read-only runtime");
    let pool = runtime.backend().pool_arc();
    let warm_server = KhiveMcpServer::new(runtime).expect("default read-only pack registry");
    let before = pool.writer_acquisition_snapshot();
    warm_server.warm_all().await;
    assert_eq!(
        pool.writer_acquisition_snapshot(),
        before,
        "default daemon pack warm must remain outside the read-only writer plane"
    );
}

#[cfg(unix)]
#[tokio::test]
#[serial]
#[serial_test::serial(config_ledger)]
async fn multi_backend_schedule_tick_and_warm_use_each_assigned_backend_mode() {
    if crate::test_isolation::rerun_with_private_home() {
        return;
    }

    use std::os::unix::fs::PermissionsExt;

    let seat_dir = tempfile::tempdir().expect("seat tempdir");
    let _seat_env = SeatEnv::enter(seat_dir.path());
    std::env::remove_var("KHIVE_DB");
    std::env::remove_var("KHIVE_ACTOR");
    std::env::remove_var("KHIVE_PACKS");
    std::env::remove_var("KHIVE_REQUIRE_ATTRIBUTED_ACTOR");

    let main_db = seat_dir.path().join("read-only-main.db");
    let schedule_db = seat_dir.path().join("writable-schedule.db");
    for path in [&main_db, &schedule_db] {
        KhiveRuntime::new(RuntimeConfig {
            db_path: Some(path.clone()),
            ..RuntimeConfig::no_embeddings()
        })
        .expect("create migrated backend");
    }
    let mut permissions = std::fs::metadata(&main_db).unwrap().permissions();
    permissions.set_mode(0o444);
    std::fs::set_permissions(&main_db, permissions).unwrap();
    freeze_snapshot_sidecars(&main_db);

    let config_path = write_config(
        seat_dir.path(),
        &format!(
            r#"
[[backends]]
name = "main"
kind = "sqlite"
path = "{main}"
read_only = true

[[backends]]
name = "schedule-backend"
kind = "sqlite"
path = "{schedule}"

[packs.schedule]
backend = "schedule-backend"
"#,
            main = main_db.display(),
            schedule = schedule_db.display(),
        ),
    );

    use clap::Parser;
    let args = Args::parse_from([
        "mcp",
        "--config",
        config_path.to_str().expect("utf8 path"),
        "--no-embed",
        "--pack",
        "kg",
        "--pack",
        "schedule",
    ]);
    let (server, schedule_rt) = build_server(&args)
        .await
        .expect("mixed-mode server must build");
    assert!(
            schedule_rt.is_some(),
            "a read-only main backend must not suppress schedule when schedule's own backend is writable"
        );
    let schedule_pool = schedule_rt
        .as_ref()
        .expect("writable schedule runtime")
        .backend()
        .pool_arc();
    let schedule_before = schedule_pool.writer_acquisition_snapshot();
    server.warm_all().await;
    assert_eq!(
        schedule_pool.writer_acquisition_snapshot(),
        schedule_before,
        "warming other packs must not add schedule-backend writer traffic"
    );

    let read_only_schedule_db = seat_dir.path().join("read-only-schedule-secondary.db");
    KhiveRuntime::new(RuntimeConfig {
        db_path: Some(read_only_schedule_db.clone()),
        ..RuntimeConfig::no_embeddings()
    })
    .expect("create migrated read-only schedule source");
    let mut permissions = std::fs::metadata(&read_only_schedule_db)
        .unwrap()
        .permissions();
    permissions.set_mode(0o444);
    std::fs::set_permissions(&read_only_schedule_db, permissions).unwrap();
    freeze_snapshot_sidecars(&read_only_schedule_db);
    let writable_main_db = seat_dir.path().join("writable-main.db");
    KhiveRuntime::new(RuntimeConfig {
        db_path: Some(writable_main_db.clone()),
        ..RuntimeConfig::no_embeddings()
    })
    .expect("create migrated writable main");
    let config_path = write_config(
        seat_dir.path(),
        &format!(
            r#"
[[backends]]
name = "main"
kind = "sqlite"
path = "{main}"

[[backends]]
name = "schedule-backend"
kind = "sqlite"
path = "{schedule}"
read_only = true

[packs.schedule]
backend = "schedule-backend"
"#,
            main = writable_main_db.display(),
            schedule = read_only_schedule_db.display(),
        ),
    );
    let args = Args::parse_from([
        "mcp",
        "--config",
        config_path.to_str().expect("utf8 path"),
        "--no-embed",
        "--pack",
        "kg",
        "--pack",
        "schedule",
    ]);
    let (_server, schedule_rt) = build_server(&args)
        .await
        .expect("mixed-mode server must build");
    assert!(
        schedule_rt.is_none(),
        "a writable main backend must not enable schedule when schedule's own backend is read-only"
    );
}

#[test]
#[cfg(feature = "pack-blob")]
#[serial_test::serial(config_ledger)]
fn client_role_never_starts_the_blob_upload_component() {
    use clap::Parser;
    let directory = tempfile::tempdir().expect("blob directory");
    let runtime = KhiveRuntime::memory().expect("runtime");
    runtime
        .install_blob_store(std::sync::Arc::new(
            khive_db::stores::blob::FsBlobStore::new(directory.path().to_path_buf(), 0)
                .expect("blob store"),
        ))
        .expect("install blob store");
    let mut builder = khive_runtime::VerbRegistryBuilder::new();
    builder.register(khive_pack_blob::BlobPack::new(runtime));
    let server = KhiveMcpServer::from_registry(builder.build().expect("blob registry"));
    assert!(server.blob_upload_manager().is_some());

    for argv in [vec!["mcp"], vec!["mcp", "--transport", "http"]] {
        let args = Args::parse_from(argv);
        assert_eq!(
            start_daemon_components_if_daemon(&args, &server, None),
            0,
            "only --daemon may start the upload sweeper, even with an admitted manager"
        );
    }
}

#[test]
#[serial_test::serial(config_ledger)]
fn client_role_never_starts_the_schedule_component() {
    use clap::Parser;
    let args = Args::parse_from(["mcp"]);
    let cfg = RuntimeConfig {
        db_path: None,
        default_namespace: Namespace::parse("local").unwrap(),
        embedding_model: None,
        additional_embedding_models: vec![],
        packs: vec!["kg".to_string(), "schedule".to_string()],
        ..Default::default()
    };
    let rt = KhiveRuntime::new(cfg).expect("runtime");
    let server = KhiveMcpServer::new(rt.clone()).expect("server");

    assert_eq!(
        start_daemon_components_if_daemon(&args, &server, Some(rt)),
        0,
        "stdio/client role must not own background schedule work"
    );
}

#[tokio::test]
#[serial]
#[serial_test::serial(config_ledger)]
async fn build_server_schedule_tick_runtime_satisfies_strict_actor_mode_like_the_live_server() {
    if crate::test_isolation::rerun_with_private_home() {
        return;
    }

    // Regression for the exact "strict actor mode can make every tick
    // fail" scenario this fix addressed: before this fix, the
    // tick's separately-reconstructed `RuntimeConfig::default()` carried
    // NO actor regardless of what `--actor` the daemon itself was given,
    // so a strict-mode daemon's tick would trip `enforce_strict_actor_mode`
    // on every single pass even though the live server's own actor was
    // configured correctly. `build_server` must both (a) succeed under
    // strict mode when an actor IS configured, and (b) hand back a
    // schedule-tick runtime carrying that SAME actor — proving the tick
    // no longer performs its own, separately-failing resolution.
    let seat_dir = tempfile::tempdir().expect("seat tempdir");
    let _seat_env = SeatEnv::enter(seat_dir.path());
    std::env::remove_var("KHIVE_DB");
    std::env::remove_var("KHIVE_ACTOR");
    std::env::remove_var("KHIVE_PACKS");
    let prev_strict = std::env::var("KHIVE_REQUIRE_ATTRIBUTED_ACTOR").ok();
    std::env::set_var("KHIVE_REQUIRE_ATTRIBUTED_ACTOR", "1");

    use clap::Parser;
    let args = Args::parse_from([
        "mcp",
        "--db",
        ":memory:",
        "--actor",
        "lambda:strict-mode-tenant",
        "--pack",
        "kg",
        "--pack",
        "comm",
        "--pack",
        "schedule",
    ]);

    let result = build_server(&args).await;

    match prev_strict {
        Some(v) => std::env::set_var("KHIVE_REQUIRE_ATTRIBUTED_ACTOR", v),
        None => std::env::remove_var("KHIVE_REQUIRE_ATTRIBUTED_ACTOR"),
    }

    let (_server, schedule_rt) = result
        .expect("build_server must succeed under strict mode when --actor is properly configured");
    let rt = schedule_rt.expect("\"schedule\" pack was explicitly requested");
    assert_eq!(
        rt.config().actor_id.as_deref(),
        Some("lambda:strict-mode-tenant"),
        "the tick's runtime must carry the same actor identity that satisfied strict \
             mode at daemon boot, not a separately-resolved, unattributed default"
    );
}

#[tokio::test]
#[serial]
#[serial_test::serial(config_ledger)]
async fn build_server_schedule_tick_uses_the_declared_multi_backend_not_main() {
    if crate::test_isolation::rerun_with_private_home() {
        return;
    }

    // Multi-backend (ADR-028 [[backends]]) config-backed targeting: the
    // "schedule" pack is explicitly routed to its OWN backend, distinct
    // from "main". `build_server`'s returned schedule-tick runtime must
    // WRITE INTO that declared backend's file, not main's — proving the
    // correct per-pack runtime is threaded through for
    // multi-backend boots too, not only the single-backend common case.
    // (`RuntimeConfig.db_path` is not itself a reliable signal here —
    // per-pack multi-backend runtimes only override `backend_id`, not
    // `db_path` — so this test verifies the actual bound storage file by
    // writing a marker row and re-opening both declared backend files
    // independently.)
    let seat_dir = tempfile::tempdir().expect("seat tempdir");
    let _seat_env = SeatEnv::enter(seat_dir.path());
    std::env::remove_var("KHIVE_DB");
    std::env::remove_var("KHIVE_ACTOR");
    std::env::remove_var("KHIVE_PACKS");
    std::env::remove_var("KHIVE_REQUIRE_ATTRIBUTED_ACTOR");

    let main_db = seat_dir.path().join("main.db");
    let schedule_db = seat_dir.path().join("schedule-backend.db");
    let config_path = write_config(
        seat_dir.path(),
        &format!(
            r#"
[[backends]]
name = "main"
kind = "sqlite"
path = "{main}"

[[backends]]
name = "schedule-backend"
kind = "sqlite"
path = "{schedule}"

[packs.schedule]
backend = "schedule-backend"
"#,
            main = main_db.display(),
            schedule = schedule_db.display(),
        ),
    );

    use clap::Parser;
    let args = Args::parse_from(["mcp", "--config", config_path.to_str().expect("utf8 path")]);

    let (_server, schedule_rt) = build_server(&args)
        .await
        .expect("build_server must succeed");
    let rt = schedule_rt.expect("schedule pack is loaded by default and declared here");

    let marker_content = "adr106-multi-backend-schedule-marker";
    let ns = Namespace::parse("local").expect("ns");
    let token = rt.authorize(ns).expect("authorize schedule runtime");
    let store = rt.notes(&token).expect("notes store");
    store
        .upsert_note(khive_storage::note::Note::new(
            "local",
            "observation",
            marker_content,
        ))
        .await
        .expect("write marker note through the tick's runtime");

    // Re-open each declared backend file independently (the original
    // `_server`/`rt` are dropped-in-scope-still-alive but this is a
    // sequential, not concurrent, re-open) and confirm the marker landed
    // in "schedule-backend.db" only.
    let count_marker_notes = |path: std::path::PathBuf| async move {
        let cfg = RuntimeConfig {
            db_path: Some(path),
            default_namespace: Namespace::parse("local").unwrap(),
            embedding_model: None,
            additional_embedding_models: vec![],
            ..RuntimeConfig::default()
        };
        let probe_rt = KhiveRuntime::new(cfg).expect("reopen backend file");
        let ns = Namespace::parse("local").unwrap();
        let token = probe_rt.authorize(ns).expect("authorize probe");
        let store = probe_rt.notes(&token).expect("notes store");
        let page = store
            .query_notes(
                "local",
                Some("observation"),
                khive_storage::types::PageRequest {
                    limit: 10,
                    offset: 0,
                },
            )
            .await
            .expect("query observation notes");
        page.items
            .into_iter()
            .filter(|n| n.content == marker_content)
            .count()
    };

    assert_eq!(
        count_marker_notes(schedule_db.clone()).await,
        1,
        "the marker written through the tick's runtime must be present in the declared \
             \"schedule-backend\" backend file"
    );
    assert_eq!(
        count_marker_notes(main_db.clone()).await,
        0,
        "the marker must be ABSENT from \"main\" — the tick's runtime must not have \
             silently written into the main backend instead of the declared schedule backend"
    );
}

/// Multi-backend ACTION-DISPATCH routing (PR #782):
/// `schedule` defaults to "main" (no `[packs.schedule]`
/// entry declared), while `kg` — the pack whose `create` verb the stored
/// action below replays — is routed to a SEPARATE declared backend. A due
/// scheduled event whose action writes through `kg` must land its side
/// effect in `kg`'s OWN declared backend, never "main".
///
/// This is the regression the prior fix was missing: it
/// fixed SCANNING (`scheduled_event` rows now correctly read from
/// `schedule`'s own backend, proven by
/// `build_server_schedule_tick_uses_the_declared_multi_backend_not_main`
/// above) but not DISPATCH — the drain replayed every stored action
/// through a throwaway `KhiveMcpServer::new(schedule_rt.clone())`, which
/// registers EVERY pack against the schedule backend alone. This test
/// drives the drain through `run_pending_events_on(&rt, &server, ..)`
/// with the daemon's REAL, fully-wired `server` (as
/// supervised schedule component now captures it) and asserts the
/// replayed action's own write shows up only in `kg`'s declared backend.
#[tokio::test]
#[cfg(feature = "pack-schedule")]
#[serial]
#[serial_test::serial(config_ledger)]
async fn build_server_schedule_tick_dispatches_actions_through_the_declared_multi_backend_not_schedule(
) {
    if crate::test_isolation::rerun_with_private_home() {
        return;
    }

    let seat_dir = tempfile::tempdir().expect("seat tempdir");
    let _seat_env = SeatEnv::enter(seat_dir.path());
    std::env::remove_var("KHIVE_DB");
    std::env::remove_var("KHIVE_ACTOR");
    std::env::remove_var("KHIVE_PACKS");
    std::env::remove_var("KHIVE_REQUIRE_ATTRIBUTED_ACTOR");

    let main_db = seat_dir.path().join("main.db");
    let kg_db = seat_dir.path().join("kg-backend.db");
    let config_path = write_config(
        seat_dir.path(),
        &format!(
            r#"
[[backends]]
name = "main"
kind = "sqlite"
path = "{main}"

[[backends]]
name = "kg-backend"
kind = "sqlite"
path = "{kg}"

[packs.kg]
backend = "kg-backend"
"#,
            main = main_db.display(),
            kg = kg_db.display(),
        ),
    );

    use clap::Parser;
    let args = Args::parse_from([
        "mcp",
        "--config",
        config_path.to_str().expect("utf8 path"),
        "--no-embed",
    ]);

    let (server, schedule_rt) = build_server(&args)
        .await
        .expect("build_server must succeed");
    // No `[packs.schedule]` entry above, so it defaults to "main".
    let rt = schedule_rt.expect("schedule pack is loaded by default");
    assert!(
        rt.config().embedding_model.is_none() && rt.config().additional_embedding_models.is_empty(),
        "the backend-routing fixture must remain independent of external embedding models"
    );

    let marker = "adr106-multi-backend-dispatch-marker";
    let action_dsl = format!("create(kind=\"observation\", content=\"{marker}\")");
    let past = (chrono::Utc::now() - chrono::Duration::seconds(5)).to_rfc3339();
    let repeat: Option<&str> = None;
    let fired_at: Option<&str> = None;
    let cancelled_at: Option<&str> = None;
    let props = serde_json::json!({
        "trigger_at": past,
        "repeat": repeat,
        "status": "pending",
        "event_type": "schedule",
        "payload": action_dsl,
        "fired_at": fired_at,
        "cancelled_at": cancelled_at,
        // The schedule pack stamps the creating token's actor; this
        // fixture writes through the runtime directly, so it must carry
        // the provenance itself — the drain fail-closes without it.
        "created_by_actor": "local",
    });
    let ns = Namespace::parse("local").expect("ns");
    let token = rt.authorize(ns).expect("authorize schedule runtime");
    let scheduled = rt
        .create_note(
            &token,
            "scheduled_event",
            None,
            &action_dsl,
            None,
            Some(props),
            vec![],
        )
        .await
        .expect("create scheduled_event through the schedule runtime");
    rt.events(&token)
        .expect("schedule event store")
        .append_event(
            khive_storage::Event::new(
                "local",
                khive_pack_schedule::CREATOR_PROVENANCE_VERB,
                khive_types::EventKind::Audit,
                khive_types::SubstrateKind::Note,
                format!("{}:{}", token.actor().kind, token.actor().id),
            )
            .with_target(scheduled.id)
            .with_payload(serde_json::json!({
                "provenance": khive_pack_schedule::CREATOR_PROVENANCE_MARKER_V1,
                "event_type": "schedule",
            })),
        )
        .await
        .expect("append schedule creator provenance");

    let summary = crate::pending_events::run_pending_events_on(&rt, &server, false)
        .await
        .expect("drain");
    assert_eq!(
        summary.fired + summary.advanced,
        1,
        "the due event must be dispatched, got summary={summary:?}"
    );
    assert_eq!(summary.failed, 0, "dispatch must not fail: {summary:?}");

    let count_marker_notes = |path: std::path::PathBuf| async move {
        let cfg = RuntimeConfig {
            db_path: Some(path),
            default_namespace: Namespace::parse("local").unwrap(),
            embedding_model: None,
            additional_embedding_models: vec![],
            ..RuntimeConfig::default()
        };
        let probe_rt = KhiveRuntime::new(cfg).expect("reopen backend file");
        let ns = Namespace::parse("local").unwrap();
        let token = probe_rt.authorize(ns).expect("authorize probe");
        let store = probe_rt.notes(&token).expect("notes store");
        let page = store
            .query_notes(
                "local",
                Some("observation"),
                khive_storage::types::PageRequest {
                    limit: 10,
                    offset: 0,
                },
            )
            .await
            .expect("query observation notes");
        page.items
            .into_iter()
            .filter(|n| n.content == marker)
            .count()
    };

    assert_eq!(
        count_marker_notes(kg_db.clone()).await,
        1,
        "the replayed create(kind=\"observation\") action must land in the kg pack's OWN \
             declared backend (\"kg-backend\"), not the schedule backend"
    );
    assert_eq!(
        count_marker_notes(main_db.clone()).await,
        0,
        "the marker must be ABSENT from \"main\" (the schedule backend) — dispatching \
             through a throwaway single-runtime server built from the schedule runtime alone \
             would have written it here instead"
    );
}

// --- channel_error_class / record_channel_heartbeat (khive #606) ---

#[cfg(feature = "channel-email")]
mod channel_heartbeat_tests {
    use super::*;
    use khive_channel::ChannelError;
    use khive_runtime::{KhiveRuntime, VerbRegistryBuilder};

    #[test]
    fn auth_maps_to_auth_class() {
        assert_eq!(channel_error_class(&ChannelError::Auth("x".into())), "auth");
    }

    #[test]
    fn transport_maps_to_transport_class() {
        assert_eq!(
            channel_error_class(&ChannelError::Transport("x".into())),
            "transport"
        );
    }

    #[test]
    fn config_maps_to_config_class() {
        assert_eq!(
            channel_error_class(&ChannelError::Config("x".into())),
            "config"
        );
    }

    #[test]
    fn unauthorized_sender_and_invalid_envelope_map_to_config_class() {
        // Never produced by poll/connect in practice (see is_backoff_eligible's doc
        // comment), but the mapping must still be total and defensible if it ever
        // does surface from a future adapter.
        assert_eq!(
            channel_error_class(&ChannelError::UnauthorizedSender("x".into())),
            "config"
        );
        assert_eq!(
            channel_error_class(&ChannelError::InvalidEnvelope("x".into())),
            "config"
        );
    }

    /// `record_channel_heartbeat` must be best-effort: a heartbeat dispatch
    /// failure (comm pack not loaded) must not panic the poll loop.
    #[tokio::test]
    async fn record_heartbeat_is_best_effort_when_comm_pack_absent() {
        let registry = VerbRegistryBuilder::new()
            .build()
            .expect("empty registry builds");

        // comm pack is not loaded, so "comm.heartbeat" is an unknown verb — this
        // must return without panicking (the caller only logs a warning).
        record_channel_heartbeat(
            &registry,
            "email",
            "recipient@example.com",
            HeartbeatOutcome::Success {
                held_messages: 0,
                quarantined_after_hold: 0,
            },
            None,
        )
        .await;
    }

    /// End-to-end: a successful poll outcome persists via `comm.heartbeat` and
    /// is readable via `comm.health` — the same wiring the live poll loop uses.
    #[tokio::test]
    async fn record_heartbeat_success_is_visible_via_comm_health() {
        let runtime = KhiveRuntime::memory().expect("in-memory runtime");
        let mut builder = VerbRegistryBuilder::new();
        khive_runtime::PackRegistry::register_packs(
            &["kg".to_string(), "comm".to_string()],
            runtime.clone(),
            &mut builder,
        )
        .expect("register kg+comm through the factory path");
        let registry = builder.build().expect("registry builds");

        record_channel_heartbeat(
            &registry,
            "email",
            "recipient@example.com",
            HeartbeatOutcome::Success {
                held_messages: 0,
                quarantined_after_hold: 0,
            },
            None,
        )
        .await;

        let health = registry
            .dispatch("comm.health", serde_json::json!({}))
            .await
            .expect("health succeeds");
        let channels = health["channels"].as_array().expect("channels array");
        assert_eq!(channels.len(), 1);
        assert_eq!(channels[0]["channel_kind"].as_str(), Some("email"));
        assert_eq!(
            channels[0]["channel_slug"].as_str(),
            Some("recipient@example.com")
        );
        assert_eq!(channels[0]["poll_interval_secs"].as_u64(), Some(5));
        assert_eq!(channels[0]["stalled"].as_bool(), Some(false));
    }

    /// A writer that reports holds maintains them on its heartbeat row:
    /// `consecutive_held_polls` counts successive held polls, a failed poll
    /// leaves the hold facts as they were, and a poll without a hold resets
    /// the count while `last_held_at` keeps the last hold.
    #[tokio::test]
    async fn held_polls_are_counted_on_the_heartbeat_and_reset_by_a_clean_poll() {
        let runtime = KhiveRuntime::memory().expect("in-memory runtime");
        let mut builder = VerbRegistryBuilder::new();
        khive_runtime::PackRegistry::register_packs(
            &["kg".to_string(), "comm".to_string()],
            runtime.clone(),
            &mut builder,
        )
        .expect("register kg+comm through the factory path");
        let registry = builder.build().expect("registry builds");
        let slug = "inbox@example.com";
        async fn first_channel(registry: &khive_runtime::VerbRegistry) -> serde_json::Value {
            let health = registry
                .dispatch("comm.health", serde_json::json!({}))
                .await
                .expect("health succeeds");
            health["channels"][0].clone()
        }

        for _ in 0..3 {
            record_channel_heartbeat(
                &registry,
                "email",
                slug,
                HeartbeatOutcome::Success {
                    held_messages: 2,
                    quarantined_after_hold: 0,
                },
                None,
            )
            .await;
        }
        let held = first_channel(&registry).await;
        assert_eq!(held["consecutive_held_polls"], 3, "{held}");
        assert_eq!(held["held_messages"], 2, "{held}");
        let last_held_at = held["last_held_at"].clone();
        assert!(last_held_at.is_string(), "{held}");
        assert!(held["last_quarantined_after_hold_at"].is_null(), "{held}");

        record_channel_heartbeat(
            &registry,
            "email",
            slug,
            HeartbeatOutcome::Failure {
                class: "transport",
                message: "connection reset".to_string(),
            },
            None,
        )
        .await;
        let after_failure = first_channel(&registry).await;
        assert_eq!(after_failure["consecutive_failures"], 1, "{after_failure}");
        assert_eq!(
            after_failure["consecutive_held_polls"], 3,
            "{after_failure}"
        );
        assert_eq!(after_failure["held_messages"], 2, "{after_failure}");

        record_channel_heartbeat(
            &registry,
            "email",
            slug,
            HeartbeatOutcome::Success {
                held_messages: 0,
                quarantined_after_hold: 1,
            },
            None,
        )
        .await;
        let released = first_channel(&registry).await;
        assert_eq!(released["consecutive_held_polls"], 0, "{released}");
        assert_eq!(released["held_messages"], 0, "{released}");
        assert_eq!(released["last_held_at"], last_held_at, "{released}");
        assert!(
            released["last_quarantined_after_hold_at"].is_string(),
            "{released}"
        );

        let error = registry
            .dispatch(
                "comm.heartbeat",
                serde_json::json!({
                    "namespace": khive_pack_comm::CHANNEL_HEALTH_NAMESPACE,
                    "channel_kind": "email",
                    "channel_slug": slug,
                    "outcome": "failure",
                    "error_class": "transport",
                    "held_messages": 1,
                }),
            )
            .await
            .expect_err("a failed poll read no page, so it carries no hold counts");
        assert!(
            matches!(error, khive_runtime::RuntimeError::InvalidInput(_)),
            "{error:?}"
        );
    }

    /// #606: a daemon polling under a
    /// non-local `KHIVE_EMAIL_INGEST_NAMESPACE` must not cause a client-role
    /// no-arg `comm.health()` to report empty state. `record_channel_heartbeat`
    /// takes no `namespace` parameter — the write is unconditionally pinned to
    /// `khive_pack_comm::CHANNEL_HEALTH_NAMESPACE` — so this regression proves
    /// the heartbeat row is visible via the default (local-scoped) `comm.health`
    /// read even though this daemon's *messages* are configured to ingest into
    /// a completely different namespace.
    #[tokio::test]
    async fn heartbeat_visible_via_health_regardless_of_configured_ingest_namespace() {
        let runtime = KhiveRuntime::memory().expect("in-memory runtime");
        let mut builder = VerbRegistryBuilder::new();
        khive_runtime::PackRegistry::register_packs(
            &["kg".to_string(), "comm".to_string()],
            runtime.clone(),
            &mut builder,
        )
        .expect("register kg+comm through the factory path");
        let registry = builder.build().expect("registry builds");

        // Simulates `KHIVE_EMAIL_INGEST_NAMESPACE=lambda:mybot`: comm.ingest for
        // an inbound message would target this namespace, but the heartbeat
        // write must ignore it entirely.
        let configured_ingest_namespace = "lambda:mybot";
        let ingest_params = serde_json::json!({
            "namespace": configured_ingest_namespace,
            "from": "email:sender@example.com",
            "to": "email:recipient@example.com",
            "content": "hello",
            "channel_kind": "email",
            "external_id": "test-msg-1",
            "default_inbound_actor": "lambda:mybot",
        });
        registry
            .dispatch("comm.ingest", ingest_params)
            .await
            .expect("message ingest into the configured namespace succeeds");

        record_channel_heartbeat(
            &registry,
            "email",
            "recipient@example.com",
            HeartbeatOutcome::Success {
                held_messages: 0,
                quarantined_after_hold: 0,
            },
            None,
        )
        .await;

        // A no-arg client-role comm.health() call must see the heartbeat row —
        // it must NOT report role="client" with an empty channels array just
        // because messages are configured to ingest into a non-local namespace.
        let health = registry
            .dispatch("comm.health", serde_json::json!({}))
            .await
            .expect("health succeeds");
        assert_eq!(health["role"].as_str(), Some("daemon"));
        let channels = health["channels"].as_array().expect("channels array");
        assert_eq!(
            channels.len(),
            1,
            "heartbeat row must be visible to a no-arg client comm.health() call \
                 regardless of the configured message-ingest namespace"
        );
        assert_eq!(channels[0]["channel_kind"].as_str(), Some("email"));
        assert_eq!(
            channels[0]["channel_slug"].as_str(),
            Some("recipient@example.com")
        );
    }
}

// --- ChannelRegistry composite-key production path ---

#[cfg(feature = "channel-email")]
mod composite_key_registry_tests {
    use super::*;
    use async_trait::async_trait;
    use chrono::{DateTime, Utc};
    use khive_channel::{Channel, ChannelEnvelope, ChannelError, ChannelRegistry};
    use khive_runtime::{KhiveRuntime, VerbRegistryBuilder};
    use std::sync::Arc;

    /// Two independent inboxes that both report `kind() == "email"` but
    /// distinct `slug()` mailbox addresses, exactly like two configured
    /// `EmailChannel` credentials would.
    struct TwoMailboxChannel {
        slug: String,
    }

    #[async_trait]
    impl Channel for TwoMailboxChannel {
        fn kind(&self) -> &'static str {
            "email"
        }

        fn slug(&self) -> String {
            self.slug.clone()
        }

        async fn send(&self, _envelope: ChannelEnvelope) -> Result<(), ChannelError> {
            Ok(())
        }

        async fn poll(&self, _since: DateTime<Utc>) -> Result<Vec<ChannelEnvelope>, ChannelError> {
            Ok(vec![])
        }
    }

    /// #606 regression guard: a PRODUCTION `ChannelRegistry` populated
    /// through the real `register()` path (not a pack-level dispatch
    /// bypassing registration) with two same-kind, different-slug adapters.
    /// Both must be registered (not collapsed) and both must be pollable by
    /// the production poll loop, producing two independent `comm.health()`
    /// rows and two independent backoff states. This test FAILS against a
    /// `kind`-only-keyed `ChannelRegistry` (both registrations collapse to
    /// `len() == 1`) and PASSES against the `(kind, slug)`-composite-keyed
    /// registry.
    #[tokio::test]
    async fn two_same_kind_channels_both_poll_and_both_persist_health_rows() {
        let mut ch_registry = ChannelRegistry::new();
        ch_registry.register(Arc::new(TwoMailboxChannel {
            slug: "mailbox-a@example.com".to_string(),
        }));
        ch_registry.register(Arc::new(TwoMailboxChannel {
            slug: "mailbox-b@example.com".to_string(),
        }));
        assert_eq!(
            ch_registry.len(),
            2,
            "two same-kind, different-slug adapters must both register, not collapse"
        );

        let runtime = KhiveRuntime::memory().expect("in-memory runtime");
        let mut builder = VerbRegistryBuilder::new();
        khive_runtime::PackRegistry::register_packs(
            &["kg".to_string(), "comm".to_string()],
            runtime.clone(),
            &mut builder,
        )
        .expect("register kg+comm through the factory path");
        let registry = builder.build().expect("registry builds");

        // Drive exactly what the production poll loop does per tick: iterate
        // the registry and record a heartbeat for every (kind, slug, channel).
        for (kind, slug, _channel) in ch_registry.iter() {
            record_channel_heartbeat(
                &registry,
                kind,
                slug,
                HeartbeatOutcome::Success {
                    held_messages: 0,
                    quarantined_after_hold: 0,
                },
                None,
            )
            .await;
        }

        let health = registry
            .dispatch("comm.health", serde_json::json!({}))
            .await
            .expect("health succeeds");
        let channels = health["channels"].as_array().expect("channels array");
        assert_eq!(
            channels.len(),
            2,
            "both mailboxes must produce independent comm.health rows"
        );
        let slugs: std::collections::BTreeSet<&str> = channels
            .iter()
            .map(|c| c["channel_slug"].as_str().expect("channel_slug present"))
            .collect();
        assert_eq!(
            slugs,
            std::collections::BTreeSet::from(["mailbox-a@example.com", "mailbox-b@example.com"])
        );
    }

    /// Backoff state independence: the production poll loop keys its
    /// `HashMap<(String, String), ImapBackoff>` by the same composite
    /// identity, so a failure on one mailbox must never throttle the other.
    #[test]
    fn backoff_state_is_independent_per_kind_slug_pair() {
        use khive_channel_email::ImapBackoff;
        use std::collections::HashMap;

        let mut backoffs: HashMap<(String, String), ImapBackoff> = HashMap::new();
        let key_a = ("email".to_string(), "mailbox-a@example.com".to_string());
        let key_b = ("email".to_string(), "mailbox-b@example.com".to_string());

        let tick_a = backoffs.entry(key_a.clone()).or_default().record_failure();
        assert!(
            !backoffs.contains_key(&key_b),
            "mailbox-b must have no backoff state after only mailbox-a fails"
        );
        assert!(tick_a.delay.as_secs() >= 1, "mailbox-a backoff engaged");

        // mailbox-b independently starts fresh and succeeds immediately.
        let backoff_b = backoffs.entry(key_b).or_default();
        backoff_b.record_success();
        assert_eq!(
            backoffs.get(&key_a).unwrap().attempt(),
            1,
            "mailbox-a's backoff attempt count must be unaffected by mailbox-b's success"
        );
    }
}

// --- note_already_delivered: outbox defensive-guard regression ---

#[cfg(feature = "channel-email")]
mod outbox_delivered_guard_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn missing_delivered_at_is_undelivered() {
        let props = json!({}).as_object().unwrap().clone();
        assert!(!note_already_delivered(&props));
    }

    #[test]
    fn explicit_null_delivered_at_is_undelivered() {
        // Regression: a note with delivered_at explicitly set to null (e.g. via a
        // curation `update`) must be treated as undelivered, matching the query
        // predicate in list.rs — not skipped forever by `.is_some()`.
        let props = json!({ "delivered_at": null }).as_object().unwrap().clone();
        assert!(!note_already_delivered(&props));
    }

    #[test]
    fn present_non_null_delivered_at_is_delivered() {
        let props = json!({ "delivered_at": "2026-06-30T12:00:00Z" })
            .as_object()
            .unwrap()
            .clone();
        assert!(note_already_delivered(&props));
    }
}

#[cfg(all(feature = "channel-email", feature = "channel-telegram"))]
mod outbound_retry_tests {
    use super::*;
    use async_trait::async_trait;
    use chrono::{DateTime, Utc};
    use khive_channel::{Channel, ChannelEnvelope, ChannelError};
    use khive_runtime::{KhiveRuntime, Namespace, NamespaceToken};
    use khive_storage::note::Note;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[derive(Clone, Copy)]
    enum SendOutcome {
        Success,
        Transient,
        Permanent,
        Auth,
    }

    struct ScriptedChannel {
        outcome: SendOutcome,
        sends: AtomicUsize,
    }

    impl ScriptedChannel {
        fn new(outcome: SendOutcome) -> Self {
            Self {
                outcome,
                sends: AtomicUsize::new(0),
            }
        }
    }

    #[async_trait]
    impl Channel for ScriptedChannel {
        fn kind(&self) -> &'static str {
            "scripted"
        }

        async fn send(&self, _envelope: ChannelEnvelope) -> Result<(), ChannelError> {
            self.sends.fetch_add(1, Ordering::SeqCst);
            match self.outcome {
                SendOutcome::Success => Ok(()),
                SendOutcome::Transient => {
                    Err(ChannelError::Transport("temporary pressure".to_string()))
                }
                SendOutcome::Permanent => Err(ChannelError::PermanentTransport(
                    "recipient rejected".to_string(),
                )),
                SendOutcome::Auth => Err(ChannelError::Auth("authentication failed".to_string())),
            }
        }

        async fn poll(&self, _since: DateTime<Utc>) -> Result<Vec<ChannelEnvelope>, ChannelError> {
            Ok(Vec::new())
        }
    }

    fn runtime() -> (KhiveRuntime, NamespaceToken, Namespace) {
        let runtime = KhiveRuntime::memory().expect("runtime");
        runtime.install_pack_owned_note_kinds(vec!["message".to_string()]);
        let namespace = Namespace::parse("local").unwrap();
        let token = runtime.authorize(namespace.clone()).expect("authorize");
        (runtime, token, namespace)
    }

    async fn seed_outbound(
        runtime: &KhiveRuntime,
        token: &NamespaceToken,
        to_actor: &str,
        extra: serde_json::Value,
    ) -> uuid::Uuid {
        let mut properties = serde_json::json!({
            "direction": "outbound",
            "to_actor": to_actor,
            "subject": "subject",
        });
        properties
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        let mut note = Note::new("local", "message", "body");
        note.properties = Some(properties);
        let id = note.id;
        runtime
            .notes(token)
            .unwrap()
            .upsert_note(note)
            .await
            .expect("seed note");
        id
    }

    #[tokio::test]
    async fn email_transient_failure_persists_backoff_and_immediate_rescan_skips() {
        let (runtime, token, namespace) = runtime();
        let id = seed_outbound(
            &runtime,
            &token,
            "email:recipient@example.com",
            serde_json::json!({}),
        )
        .await;
        let channel = ScriptedChannel::new(SendOutcome::Transient);

        channel_outbox_once(
            &channel,
            &runtime,
            &namespace,
            "sender@example.com",
            "example.com",
            &["recipient@example.com".to_string()],
            &tokio_util::sync::CancellationToken::new(),
        )
        .await
        .unwrap();
        channel_outbox_once(
            &channel,
            &runtime,
            &namespace,
            "sender@example.com",
            "example.com",
            &["recipient@example.com".to_string()],
            &tokio_util::sync::CancellationToken::new(),
        )
        .await
        .unwrap();

        assert_eq!(channel.sends.load(Ordering::SeqCst), 1);
        let note = runtime
            .notes(&token)
            .unwrap()
            .get_note(id)
            .await
            .unwrap()
            .unwrap();
        let properties = note.properties.unwrap();
        assert_eq!(properties["delivery_attempts"].as_u64(), Some(1));
        assert!(properties["next_attempt_at"].as_str().is_some());
        assert!(properties.get("delivery").is_none());
    }

    /// Regression: a definitive SMTP AUTH
    /// rejection is an account-wide condition, not a fact about the
    /// message being sent. `channel_outbox_once` must not route it
    /// through the per-note failure path -- doing so would terminally
    /// fail every note queued during an auth outage -- and must instead
    /// leave the note untouched and signal the caller to stop the
    /// component.
    #[tokio::test]
    async fn email_auth_failure_stops_component_without_touching_the_note() {
        let (runtime, token, namespace) = runtime();
        let id = seed_outbound(
            &runtime,
            &token,
            "email:recipient@example.com",
            serde_json::json!({}),
        )
        .await;
        let channel = ScriptedChannel::new(SendOutcome::Auth);

        let stop = channel_outbox_once(
            &channel,
            &runtime,
            &namespace,
            "sender@example.com",
            "example.com",
            &["recipient@example.com".to_string()],
            &tokio_util::sync::CancellationToken::new(),
        )
        .await;

        assert!(
            matches!(stop, Err(crate::components::ComponentError::Permanent(_))),
            "an AUTH rejection must signal the loop to stop"
        );
        let note = runtime
            .notes(&token)
            .unwrap()
            .get_note(id)
            .await
            .unwrap()
            .unwrap();
        let properties = note.properties.unwrap_or_default();
        assert!(
            properties.get("delivery").is_none(),
            "an account-wide auth rejection must not terminally fail the note"
        );
        assert!(
            properties.get("delivery_attempts").is_none(),
            "an account-wide auth rejection must not consume a per-note retry attempt"
        );
    }

    #[tokio::test]
    async fn telegram_transient_and_permanent_outcomes_have_durable_parity() {
        let (runtime, token, namespace) = runtime();
        let transient_id = seed_outbound(
            &runtime,
            &token,
            "telegram:maintainer",
            serde_json::json!({}),
        )
        .await;
        let transient = ScriptedChannel::new(SendOutcome::Transient);
        telegram_outbox_once(
            &transient,
            &runtime,
            &namespace,
            &tokio_util::sync::CancellationToken::new(),
        )
        .await
        .unwrap();

        let note = runtime
            .notes(&token)
            .unwrap()
            .get_note(transient_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            note.properties.unwrap()["delivery_attempts"].as_u64(),
            Some(1)
        );

        let permanent_id = seed_outbound(
            &runtime,
            &token,
            "telegram:maintainer",
            serde_json::json!({}),
        )
        .await;
        let permanent = ScriptedChannel::new(SendOutcome::Permanent);
        telegram_outbox_once(
            &permanent,
            &runtime,
            &namespace,
            &tokio_util::sync::CancellationToken::new(),
        )
        .await
        .unwrap();

        let note = runtime
            .notes(&token)
            .unwrap()
            .get_note(permanent_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            note.properties.unwrap()["delivery"].as_str(),
            Some("failed")
        );
    }

    #[tokio::test]
    async fn telegram_success_clears_retry_state() {
        let (runtime, token, namespace) = runtime();
        let id = seed_outbound(
            &runtime,
            &token,
            "telegram:maintainer",
            serde_json::json!({
                "delivery_attempts": 2,
                "next_attempt_at": "2000-01-01T00:00:00Z",
            }),
        )
        .await;
        let channel = ScriptedChannel::new(SendOutcome::Success);
        telegram_outbox_once(
            &channel,
            &runtime,
            &namespace,
            &tokio_util::sync::CancellationToken::new(),
        )
        .await
        .unwrap();

        let note = runtime
            .notes(&token)
            .unwrap()
            .get_note(id)
            .await
            .unwrap()
            .unwrap();
        let properties = note.properties.unwrap();
        assert_eq!(properties["delivery"].as_str(), Some("delivered"));
        assert!(properties.get("delivery_attempts").is_none());
        assert!(properties.get("next_attempt_at").is_none());
    }
}

/// #1856 multi-backend regression: the owner-only `external_id` claim
/// must use the same KG-routed runtime as outbox list/update dispatch.
/// The default backend deliberately contains no message row; using its
/// runtime makes the claim fail and suppresses the external send.
#[cfg(feature = "channel-email")]
mod routed_email_outbox_tests {
    use super::*;
    use async_trait::async_trait;
    use chrono::{DateTime, Utc};
    use khive_channel::{Channel, ChannelEnvelope, ChannelError};
    use khive_runtime::PackConfig;
    use std::sync::Mutex;

    #[derive(Default)]
    struct RecordingChannel {
        sent: Mutex<Vec<ChannelEnvelope>>,
    }

    #[async_trait]
    impl Channel for RecordingChannel {
        fn kind(&self) -> &'static str {
            "email"
        }

        async fn send(&self, envelope: ChannelEnvelope) -> Result<(), ChannelError> {
            self.sent.lock().unwrap().push(envelope);
            Ok(())
        }

        async fn poll(&self, _since: DateTime<Utc>) -> Result<Vec<ChannelEnvelope>, ChannelError> {
            Ok(Vec::new())
        }
    }

    #[tokio::test]
    #[serial]
    #[serial(config_ledger)]
    async fn kg_secondary_runtime_owns_external_id_claim_and_delivery_mark() {
        let dir = tempfile::tempdir().unwrap();
        let main_path = dir.path().join("main.db");
        let kg_path = dir.path().join("kg-secondary.db");
        let khive_cfg = KhiveConfig {
            backends: vec![
                BackendConfig {
                    name: BackendId::MAIN.to_string(),
                    kind: BackendKind::Sqlite,
                    path: Some(main_path.clone()),
                    cache_mb: None,
                    journal_mode: None,
                    wal_ceiling_bytes: None,
                    disk_reserve_bytes: None,
                    disk_guard_deadline_ms: None,
                    served_kinds: None,
                    read_only: false,
                },
                BackendConfig {
                    name: "kg-store".to_string(),
                    kind: BackendKind::Sqlite,
                    path: Some(kg_path.clone()),
                    cache_mb: None,
                    journal_mode: None,
                    wal_ceiling_bytes: None,
                    disk_reserve_bytes: None,
                    disk_guard_deadline_ms: None,
                    served_kinds: None,
                    read_only: false,
                },
            ],
            packs: HashMap::from([
                (
                    "kg".to_string(),
                    PackConfig {
                        backend: "kg-store".to_string(),
                        verbs_disabled: Vec::new(),
                        no_embed: false,
                    },
                ),
                (
                    "comm".to_string(),
                    PackConfig {
                        backend: "kg-store".to_string(),
                        verbs_disabled: Vec::new(),
                        no_embed: false,
                    },
                ),
            ]),
            ..KhiveConfig::default()
        };

        let multi = build_registry_for_multi_backend_inner(
            base_runtime_config_for_multi_backend(),
            &khive_cfg,
            None,
        )
        .await
        .expect("mixed-topology registry must build");
        assert_eq!(
            multi.per_pack_runtimes["kg"].backend_id().as_str(),
            "kg-store"
        );
        let server = build_server_from_multi_backend_registry(multi, &khive_cfg, None);
        let registry = server.verb_registry_clone();
        let owner_runtime = server
            .channel_outbox_runtime_clone()
            .expect("email outbox must retain the comm-routed runtime");
        assert_eq!(owner_runtime.backend_id().as_str(), "kg-store");

        let send = registry
            .dispatch(
                "comm.send",
                serde_json::json!({
                    "to": "email:recipient@example.com",
                    "subject": "routed owner claim",
                    "content": "kg-secondary-outbox-probe",
                }),
            )
            .await
            .expect("comm.send must create the outbound secondary row");
        let note_id = send["full_id"]
            .as_str()
            .expect("comm.send returns full_id")
            .to_string();

        let channel = RecordingChannel::default();
        let namespace = Namespace::parse("local").unwrap();
        channel_outbox_once(
            &channel,
            &owner_runtime,
            &namespace,
            "maintainer@example.com",
            "example.com",
            &["recipient@example.com".to_string()],
            &tokio_util::sync::CancellationToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(channel.sent.lock().unwrap().len(), 1);

        let note = registry
            .dispatch("get", serde_json::json!({ "id": note_id }))
            .await
            .expect("KG-routed get must read the delivered secondary row");
        assert!(
            note["properties"]["external_id"]
                .as_str()
                .is_some_and(|value| !value.is_empty()),
            "owner claim must persist external_id on the KG backend: {note}"
        );
        assert!(
            note["properties"]["delivered_at"]
                .as_str()
                .is_some_and(|value| !value.is_empty()),
            "successful send must persist delivered_at on the KG backend: {note}"
        );

        let main = rusqlite::Connection::open(&main_path).unwrap();
        let main_count: i64 = main
            .query_row(
                "SELECT COUNT(*) FROM notes WHERE content = 'kg-secondary-outbox-probe'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(main_count, 0, "default backend must not own the message");

        let kg = rusqlite::Connection::open(&kg_path).unwrap();
        let (external_id, delivered_at): (String, String) = kg
            .query_row(
                "SELECT json_extract(properties, '$.external_id'), \
                            json_extract(properties, '$.delivered_at') \
                     FROM notes WHERE content = 'kg-secondary-outbox-probe' \
                       AND json_extract(properties, '$.direction') = 'outbound'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert!(!external_id.is_empty());
        assert!(!delivered_at.is_empty());
    }

    /// `[packs.<name>] no_embed = true` must strip the embedder set from
    /// exactly that pack's runtime. Registration is config-driven and
    /// lazy-loading, so the registered-name lists are observable without
    /// any model files present. The kg runtime doubles as the must-match
    /// control: same base config, embedders retained.
    // Needs the gtd pack linked for the main-assigned arm.
    #[cfg(feature = "pack-gtd")]
    #[tokio::test]
    #[serial]
    #[serial(config_ledger)]
    async fn pack_no_embed_strips_embedders_from_that_runtime_only() {
        let dir = tempfile::tempdir().unwrap();
        let khive_cfg = KhiveConfig {
            backends: vec![
                BackendConfig {
                    name: BackendId::MAIN.to_string(),
                    kind: BackendKind::Sqlite,
                    path: Some(dir.path().join("main.db")),
                    cache_mb: None,
                    journal_mode: None,
                    wal_ceiling_bytes: None,
                    disk_reserve_bytes: None,
                    disk_guard_deadline_ms: None,
                    served_kinds: None,
                    read_only: false,
                },
                BackendConfig {
                    name: "comm-store".to_string(),
                    kind: BackendKind::Sqlite,
                    path: Some(dir.path().join("comm.db")),
                    cache_mb: None,
                    journal_mode: None,
                    wal_ceiling_bytes: None,
                    disk_reserve_bytes: None,
                    disk_guard_deadline_ms: None,
                    served_kinds: None,
                    read_only: false,
                },
            ],
            packs: HashMap::from([
                (
                    "comm".to_string(),
                    PackConfig {
                        backend: "comm-store".to_string(),
                        verbs_disabled: Vec::new(),
                        no_embed: true,
                    },
                ),
                // A MAIN-assigned no_embed pack: no core pointer, but its
                // core() must still carry main's embedders (a main
                // assignment used to skip the core-embedder wiring).
                (
                    "gtd".to_string(),
                    PackConfig {
                        backend: BackendId::MAIN.to_string(),
                        verbs_disabled: Vec::new(),
                        no_embed: true,
                    },
                ),
            ]),
            ..KhiveConfig::default()
        };

        // Unlike the other fixtures, keep the default embedding model so
        // the control arm has something to retain.
        let base = RuntimeConfig {
            packs: vec!["kg".to_string(), "comm".to_string(), "gtd".to_string()],
            ..base_runtime_config_for_multi_backend()
        };
        let base = RuntimeConfig {
            embedding_model: RuntimeConfig::default().embedding_model,
            ..base
        };
        assert!(
            base.embedding_model.is_some(),
            "control arm needs a configured embedder"
        );

        let multi = build_registry_for_multi_backend_inner(base, &khive_cfg, None)
            .await
            .expect("no_embed topology must build");

        assert!(
            multi.per_pack_runtimes["comm"]
                .registered_embedding_model_names()
                .is_empty(),
            "no_embed pack runtime must register zero embedders"
        );
        let main_models = multi.per_pack_runtimes["kg"].registered_embedding_model_names();
        assert!(
            !main_models.is_empty(),
            "packs without no_embed must keep the configured embedders"
        );
        // The routing contract: no_embed strips the PACK's own writes
        // only. core()-routed concept writes must embed with the main
        // runtime's wiring, or a no_embed secondary pack would silently
        // write unembedded entities into the shared graph.
        assert_eq!(
            multi.per_pack_runtimes["comm"]
                .core()
                .registered_embedding_model_names(),
            main_models,
            "no_embed pack's core() must carry the main runtime's embedders"
        );
        // Same contract for a MAIN-assigned no_embed pack, whose runtime
        // has no core pointer at all.
        assert!(
            multi.per_pack_runtimes["gtd"]
                .registered_embedding_model_names()
                .is_empty(),
            "main-assigned no_embed pack runtime must register zero embedders"
        );
        assert_eq!(
            multi.per_pack_runtimes["gtd"]
                .core()
                .registered_embedding_model_names(),
            main_models,
            "main-assigned no_embed pack's core() must carry the main runtime's embedders"
        );
    }

    /// Two-backend regression for the comm split topology: comm assigned
    /// its own backend while kg stays on main. Explicit message lists and
    /// the delivery loop's scan/claim/mark must use the comm backend.
    #[tokio::test]
    #[serial]
    #[serial(config_ledger)]
    async fn comm_secondary_runtime_owns_outbox_scan_claim_and_delivery_mark() {
        let dir = tempfile::tempdir().unwrap();
        let main_path = dir.path().join("main.db");
        let comm_path = dir.path().join("comm-secondary.db");
        let khive_cfg = KhiveConfig {
            backends: vec![
                BackendConfig {
                    name: BackendId::MAIN.to_string(),
                    kind: BackendKind::Sqlite,
                    path: Some(main_path.clone()),
                    cache_mb: None,
                    journal_mode: None,
                    wal_ceiling_bytes: None,
                    disk_reserve_bytes: None,
                    disk_guard_deadline_ms: None,
                    served_kinds: None,
                    read_only: false,
                },
                BackendConfig {
                    name: "comm-store".to_string(),
                    kind: BackendKind::Sqlite,
                    path: Some(comm_path.clone()),
                    cache_mb: None,
                    journal_mode: None,
                    wal_ceiling_bytes: None,
                    disk_reserve_bytes: None,
                    disk_guard_deadline_ms: None,
                    served_kinds: None,
                    read_only: false,
                },
            ],
            packs: HashMap::from([(
                "comm".to_string(),
                PackConfig {
                    backend: "comm-store".to_string(),
                    verbs_disabled: Vec::new(),
                    no_embed: false,
                },
            )]),
            ..KhiveConfig::default()
        };

        let multi = build_registry_for_multi_backend_inner(
            base_runtime_config_for_multi_backend(),
            &khive_cfg,
            None,
        )
        .await
        .expect("comm-secondary registry must build");
        let server = build_server_from_multi_backend_registry(multi, &khive_cfg, None);
        let registry = server.verb_registry_clone();
        let owner_runtime = server
            .channel_outbox_runtime_clone()
            .expect("email outbox must retain the comm-routed runtime");
        assert_eq!(owner_runtime.backend_id().as_str(), "comm-store");

        let send = registry
            .dispatch(
                "comm.send",
                serde_json::json!({
                    "to": "email:recipient@example.com",
                    "subject": "comm split outbox",
                    "content": "comm-secondary-outbox-probe",
                }),
            )
            .await
            .expect("comm.send must create the outbound row on the comm backend");
        let note_id = send["full_id"]
            .as_str()
            .expect("comm.send returns full_id")
            .to_string();

        let wire_list = registry
            .dispatch(
                "list",
                serde_json::json!({
                    "kind": "message",
                    "direction": "outbound",
                    "delivered": false,
                    "limit": 200,
                }),
            )
            .await
            .expect("explicit message list must succeed on comm");
        let wire_items = wire_list
            .get("items")
            .and_then(serde_json::Value::as_array)
            .cloned()
            .unwrap_or_default();
        assert!(
            wire_items
                .iter()
                .any(|item| item["id"].as_str() == Some(note_id.as_str())),
            "explicit message list must see comm's outbox: {wire_list}"
        );

        let channel = RecordingChannel::default();
        let namespace = Namespace::parse("local").unwrap();
        channel_outbox_once(
            &channel,
            &owner_runtime,
            &namespace,
            "maintainer@example.com",
            "example.com",
            &["recipient@example.com".to_string()],
            &tokio_util::sync::CancellationToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(
            channel.sent.lock().unwrap().len(),
            1,
            "non-wire scan must find and deliver the comm-backend outbox row"
        );

        let main = rusqlite::Connection::open(&main_path).unwrap();
        let main_count: i64 = main
            .query_row(
                "SELECT COUNT(*) FROM notes WHERE content = 'comm-secondary-outbox-probe'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(main_count, 0, "main backend must not own the message");

        let comm = rusqlite::Connection::open(&comm_path).unwrap();
        let (external_id, delivered_at): (String, String) = comm
            .query_row(
                "SELECT json_extract(properties, '$.external_id'), \
                            json_extract(properties, '$.delivered_at') \
                     FROM notes WHERE id = ?1 \
                       AND json_extract(properties, '$.direction') = 'outbound'",
                [&note_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert!(!external_id.is_empty());
        assert!(!delivered_at.is_empty());
    }
}

// Email startup through the helpers shared by both serve entrypoints.

#[cfg(feature = "channel-email")]
mod spawn_email_channel_loops_tests {
    use super::*;
    use async_trait::async_trait;
    use chrono::{DateTime, Utc};
    use khive_channel::{Channel, ChannelEnvelope, ChannelError};
    use std::sync::{Arc, Mutex};

    const EMAIL_ENV_VARS: &[&str] = &[
        "KHIVE_EMAIL_SMTP_HOST",
        "KHIVE_EMAIL_SMTP_PORT",
        "KHIVE_EMAIL_IMAP_HOST",
        "KHIVE_EMAIL_IMAP_PORT",
        "KHIVE_EMAIL_IMAP_MAX_MESSAGE_BYTES",
        "KHIVE_EMAIL_IMAP_MAX_PAGE_BYTES",
        "KHIVE_EMAIL_USERNAME",
        "KHIVE_EMAIL_MAILBOX",
        "KHIVE_EMAIL_MAINTAINER_ADDRESS",
        "KHIVE_EMAIL_AUTHSERV_ID",
        "KHIVE_EMAIL_PASSWORD",
        "KHIVE_EMAIL_OAUTH_TENANT_ID",
        "KHIVE_EMAIL_OAUTH_CLIENT_ID",
        "KHIVE_EMAIL_OAUTH_CLIENT_SECRET",
        "KHIVE_EMAIL_QUARANTINE_STORE",
        "KHIVE_EMAIL_SEND_ALLOWED_RECIPIENTS",
        "KHIVE_EMAIL_INGEST_NAMESPACE",
        "KHIVE_EMAIL_DEFAULT_ACTOR",
    ];

    /// RAII guard: snapshots each `KHIVE_EMAIL_*` var's current value, clears it,
    /// and restores the original value (or leaves it removed) on drop — including
    /// on panic, so a failing assertion never leaks env taint to later tests.
    struct EmailEnvGuard {
        snapshot: Vec<(&'static str, Option<String>)>,
    }

    impl EmailEnvGuard {
        fn clear() -> Self {
            let snapshot = EMAIL_ENV_VARS
                .iter()
                .map(|&var| (var, std::env::var(var).ok()))
                .collect();
            for var in EMAIL_ENV_VARS {
                std::env::remove_var(var);
            }
            Self { snapshot }
        }
    }

    impl Drop for EmailEnvGuard {
        fn drop(&mut self) {
            for (var, prev) in &self.snapshot {
                match prev {
                    Some(v) => std::env::set_var(var, v),
                    None => std::env::remove_var(var),
                }
            }
        }
    }

    fn configure_test_email() {
        std::env::set_var("KHIVE_EMAIL_SMTP_HOST", "smtp.example.invalid");
        std::env::set_var("KHIVE_EMAIL_IMAP_HOST", "imap.example.invalid");
        std::env::set_var("KHIVE_EMAIL_USERNAME", "mailbox@example.com");
        std::env::set_var("KHIVE_EMAIL_MAINTAINER_ADDRESS", "maintainer@example.com");
        std::env::set_var("KHIVE_EMAIL_AUTHSERV_ID", "mx.example.com");
        std::env::set_var("KHIVE_EMAIL_PASSWORD", "test-password");
    }

    struct OneMessageEmailChannel {
        envelope: Mutex<Option<ChannelEnvelope>>,
    }

    #[async_trait]
    impl Channel for OneMessageEmailChannel {
        fn kind(&self) -> &'static str {
            "email"
        }

        async fn send(&self, _envelope: ChannelEnvelope) -> Result<(), ChannelError> {
            Ok(())
        }

        async fn poll(&self, _since: DateTime<Utc>) -> Result<Vec<ChannelEnvelope>, ChannelError> {
            Ok(self.envelope.lock().unwrap().take().into_iter().collect())
        }
    }

    #[test]
    fn email_poll_shutdown_override_survives_cancelled_process_token() {
        let cancelled_process = tokio_util::sync::CancellationToken::new();
        cancelled_process.cancel();
        let isolated = tokio_util::sync::CancellationToken::new();
        EMAIL_POLL_TEST_SHUTDOWN.with(|slot| {
            assert!(slot.borrow().is_none());
            *slot.borrow_mut() = Some(isolated.clone());
        });

        let selected = email_poll_shutdown_token(cancelled_process);
        assert!(!selected.is_cancelled());
        selected.cancel();
        assert!(isolated.is_cancelled());
    }

    #[tokio::test(start_paused = true)]
    #[serial]
    async fn production_email_spawn_routes_unset_default_actor_to_channel_mailbox() {
        let _env_guard = EmailEnvGuard::clear();
        configure_test_email();
        assert!(std::env::var_os("KHIVE_EMAIL_DEFAULT_ACTOR").is_none());
        khive_channel_email::EmailChannel::from_env().expect("email config takes the Ok arm");

        let runtime = KhiveRuntime::memory().expect("in-memory runtime");
        let blob_dir = tempfile::tempdir().expect("blob directory");
        runtime
            .install_blob_store(Arc::new(
                khive_db::stores::blob::FsBlobStore::new(blob_dir.path().to_path_buf(), 0)
                    .expect("blob store"),
            ))
            .expect("install quarantine blob store");
        let server = KhiveMcpServer::with_packs(
            runtime,
            &["kg".to_string(), "comm".to_string(), "blob".to_string()],
        )
        .expect("server builds with comm and blob storage");
        let registry = server.verb_registry_clone();
        let mut admission = server.channel_loop_admission();
        assert!(
            admission.inbound_poll,
            "writable comm runtime admits polling"
        );
        admission.outbound_delivery = false;

        // Replace the transport and process-global shutdown token. The
        // real spawn path still resolves the actor, starts
        // channel_poll_loop, and dispatches comm.ingest.
        let test_shutdown = tokio_util::sync::CancellationToken::new();
        EMAIL_POLL_TEST_SHUTDOWN.with(|slot| {
            assert!(slot.borrow().is_none());
            *slot.borrow_mut() = Some(test_shutdown.clone());
        });
        EMAIL_POLL_TEST_CHANNEL.with(|slot| {
            assert!(slot.borrow().is_none());
            *slot.borrow_mut() = Some(Arc::new(OneMessageEmailChannel {
                envelope: Mutex::new(Some(
                    ChannelEnvelope::new(
                        "email:sender@example.com",
                        "email:mailbox@example.com",
                        "production actor wiring",
                    )
                    .with_external_id("email-production-default-actor"),
                )),
            }));
        });
        if let Some(prepared) = prepare_email_channel_loops(&server, true).unwrap() {
            let channels = isolated_test_registry(prepared.registered_channel());
            spawn_email_channel_loops_registered(&server, admission, prepared, channels);
        }
        EMAIL_POLL_TEST_CHANNEL.with(|slot| {
            assert!(
                slot.borrow_mut().take().is_none(),
                "spawn consumed fake transport"
            );
        });
        EMAIL_POLL_TEST_SHUTDOWN.with(|slot| {
            assert!(
                slot.borrow_mut().take().is_none(),
                "spawn consumed test-scoped shutdown token"
            );
        });

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        let message = loop {
            tokio::time::advance(std::time::Duration::from_millis(250)).await;
            tokio::task::yield_now().await;
            let channel_inbox = registry
                .dispatch_with_identity(
                    "comm.inbox",
                    serde_json::json!({"status": "all"}),
                    Some(khive_runtime::RequestIdentity {
                        namespace: "local".to_string(),
                        actor_id: Some("channel:email".to_string()),
                        ..Default::default()
                    }),
                )
                .await
                .expect("channel actor reads its own inbox");
            if let Some(message) = channel_inbox["messages"]
                .as_array()
                .expect("channel inbox messages")
                .iter()
                .find(|message| message["content"] == "production actor wiring")
            {
                break message.clone();
            }
            let local_inbox = registry
                .dispatch("comm.inbox", serde_json::json!({"status": "all"}))
                .await
                .expect("local actor reads its own inbox");
            assert!(
                !local_inbox["messages"]
                    .as_array()
                    .expect("local inbox messages")
                    .iter()
                    .any(|message| message["content"] == "production actor wiring"),
                "the production poll must not pass local as comm.ingest's default actor"
            );
            assert!(
                std::time::Instant::now() < deadline,
                "production polling did not ingest its test message within 30s"
            );
        };
        assert_eq!(message["properties"]["to_actor"], "channel:email");
        test_shutdown.cancel();
    }

    #[tokio::test]
    #[serial]
    async fn missing_env_hits_err_arm_without_panic() {
        let _env_guard = EmailEnvGuard::clear();

        // Prove the branch the helper depends on is actually taken: with every
        // KHIVE_EMAIL_* var cleared, EmailChannel::from_env() must fail closed.
        // Without this, the test below would pass even if from_env() wrongly hit
        // the Ok arm (it only checks "no panic").
        assert!(
                khive_channel_email::EmailChannel::from_env().is_err(),
                "with KHIVE_EMAIL_* cleared, from_env must fail closed (the Err arm the helper depends on)"
            );

        let config = RuntimeConfig {
            db_path: None,
            default_namespace: Namespace::parse("test").unwrap(),
            embedding_model: None,
            additional_embedding_models: vec![],
            packs: vec!["kg".to_string()],
            ..RuntimeConfig::default()
        };
        let runtime = KhiveRuntime::new(config).expect("in-memory runtime");
        let server = KhiveMcpServer::new(runtime).expect("server builds with kg");

        // Must not panic: EmailChannel::from_env() fails closed on the missing
        // KHIVE_EMAIL_SMTP_HOST and the fn logs a warning and returns.
        if let Some(prepared) = prepare_email_channel_loops(&server, true).unwrap() {
            let channels = isolated_test_registry(prepared.registered_channel());
            spawn_email_channel_loops_registered(
                &server,
                server.channel_loop_admission(),
                prepared,
                channels,
            );
        }
    }

    #[test]
    fn is_daemon_role_true_for_daemon_args() {
        use clap::Parser;
        let args = Args::parse_from(["mcp", "--daemon"]);
        assert!(
            is_daemon_role(&args),
            "--daemon must resolve to daemon role"
        );
    }

    #[test]
    fn is_daemon_role_false_for_client_args() {
        use clap::Parser;
        let args = Args::parse_from(["mcp"]);
        assert!(
            !is_daemon_role(&args),
            "a plain stdio client (no --daemon) must not resolve to daemon role"
        );
    }

    #[test]
    #[serial_test::serial(config_ledger)]
    fn email_plan_gates_poll_and_outbox_on_daemon_role_and_backing_runtime_modes() {
        use clap::Parser;

        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("email-read-only.db");
        let config = RuntimeConfig {
            db_path: Some(path),
            packs: vec!["kg".to_string(), "comm".to_string()],
            ..RuntimeConfig::no_embeddings()
        };
        KhiveRuntime::new(config.clone()).expect("seed exact-current snapshot");
        #[cfg(unix)]
        freeze_snapshot_sidecars(config.db_path.as_ref().expect("db path"));
        let snapshot = KhiveRuntime::new_readonly(config).expect("open read-only snapshot");
        let server = KhiveMcpServer::new(snapshot).expect("build snapshot server");

        let daemon = Args::parse_from(["mcp", "--daemon"]);
        let admitted = channel_loop_plan(&server, &daemon);
        assert!(
            !admitted.inbound_poll,
            "email polling must not start when comm.ingest/cursor/heartbeat resolve to a \
                 read-only runtime"
        );
        assert!(
            !admitted.outbound_delivery,
            "email delivery must not start when list/update resolve to a read-only runtime"
        );

        let writable = KhiveRuntime::memory().expect("writable runtime");
        let server = KhiveMcpServer::with_packs(writable, &["kg".to_string(), "comm".to_string()])
            .expect("build writable server");
        let admitted = channel_loop_plan(&server, &daemon);
        assert!(admitted.inbound_poll);
        assert!(admitted.outbound_delivery);

        let client = Args::parse_from(["mcp"]);
        let admitted = channel_loop_plan(&server, &client);
        assert!(!admitted.inbound_poll);
        assert!(!admitted.outbound_delivery);
    }

    /// Inbound polling publishes quarantined originals through `blob.put`, so
    /// a writable comm runtime beside a read-only blob runtime must not poll:
    /// every publish would fail, the cursor would hold, and the same message
    /// would be retried forever.
    #[test]
    #[serial_test::serial(config_ledger)]
    fn email_admission_refuses_inbound_polling_when_the_blob_runtime_is_read_only() {
        use crate::server::ChannelLoopAdmission;
        use std::sync::{Arc, Mutex};

        #[derive(Clone, Default)]
        struct CapturedLog(Arc<Mutex<Vec<u8>>>);
        impl std::io::Write for CapturedLog {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for CapturedLog {
            type Writer = CapturedLog;
            fn make_writer(&'a self) -> Self::Writer {
                self.clone()
            }
        }

        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("blob-read-only.db");
        let config = RuntimeConfig {
            db_path: Some(path),
            packs: vec!["kg".to_string(), "blob".to_string()],
            ..RuntimeConfig::no_embeddings()
        };
        KhiveRuntime::new(config.clone()).expect("seed exact-current snapshot");
        #[cfg(unix)]
        freeze_snapshot_sidecars(config.db_path.as_ref().expect("db path"));
        let read_only_blob = KhiveRuntime::new_readonly(config).expect("read-only blob runtime");
        assert!(read_only_blob.is_read_only());
        let writable = KhiveRuntime::memory().expect("writable runtime");

        let refused =
            ChannelLoopAdmission::for_pack_runtimes(Some(&writable), Some(&read_only_blob));
        assert!(
            !refused.inbound_poll,
            "polling must not start against a read-only blob runtime"
        );
        assert!(refused.inbound_blocked_by_read_only_blob);
        assert!(
            refused.outbound_delivery,
            "outbound delivery does not touch blob and stays admitted"
        );

        let captured = CapturedLog::default();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(captured.clone())
            .with_ansi(false)
            .without_time()
            .finish();
        tracing::subscriber::with_default(subscriber, || {
            log_inbound_refused_for_read_only_blob("email", refused);
        });
        let logged = String::from_utf8(captured.0.lock().unwrap().clone()).unwrap();
        assert!(
            logged.contains("blob pack runtime is read-only"),
            "the refusal must name the blob runtime: {logged}"
        );

        // Controls: a writable blob runtime, or no blob pack at all, leaves
        // admission exactly as comm's own writability decides it.
        let admitted = ChannelLoopAdmission::for_pack_runtimes(Some(&writable), Some(&writable));
        assert!(admitted.inbound_poll && admitted.outbound_delivery);
        assert!(!admitted.inbound_blocked_by_read_only_blob);
        let no_blob = ChannelLoopAdmission::for_pack_runtimes(Some(&writable), None);
        assert!(no_blob.inbound_poll && !no_blob.inbound_blocked_by_read_only_blob);
        let comm_read_only =
            ChannelLoopAdmission::for_pack_runtimes(Some(&read_only_blob), Some(&writable));
        assert!(!comm_read_only.inbound_poll && !comm_read_only.outbound_delivery);
    }

    fn assert_prepared_email_poll_start(args: &Args, should_start: bool) {
        // The tracked task names are process-wide. Isolate this role so a poll
        // from a concurrently running test cannot satisfy either assertion.
        if crate::test_isolation::rerun_with_private_home_configured(|command| {
            for (name, _) in std::env::vars_os() {
                if name.to_string_lossy().starts_with("KHIVE_EMAIL_") {
                    command.env_remove(name);
                }
            }
        }) {
            return;
        }
        configure_test_email();
        let runtime = KhiveRuntime::memory().expect("in-memory runtime");
        let server = KhiveMcpServer::with_packs(runtime, &["kg".to_owned(), "comm".to_owned()])
            .expect("writable email server");
        let mut admission = server.channel_loop_admission();
        assert!(
            admission.inbound_poll,
            "the backing runtime must admit polling"
        );
        admission.outbound_delivery = false;
        let server = server.with_channel_loop_admission(admission);
        let prepared = prepare_email_channel_loops(&server, true)
            .expect("valid email configuration")
            .expect("both roles receive a prepared email channel");
        let channels = isolated_test_registry(prepared.registered_channel());

        // A cancelled token keeps the poll offline. Tracking registers the name
        // synchronously, before the current-thread runtime can poll the new task.
        let shutdown = tokio_util::sync::CancellationToken::new();
        shutdown.cancel();
        EMAIL_POLL_TEST_SHUTDOWN.with(|slot| assert!(slot.replace(Some(shutdown)).is_none()));
        let poll_started = || {
            khive_runtime::background_task_names()
                .iter()
                .any(|name| name == "email_channel_poll")
        };
        assert!(
            !poll_started(),
            "fresh process already tracks an email poll"
        );
        spawn_email_channel_loops_if_daemon_registered(&server, args, Some(prepared), channels);
        assert_eq!(
            poll_started(),
            should_start,
            "email poll launch for this host role"
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn daemon_role_gate_spawns_without_panic() {
        use clap::Parser;
        assert_prepared_email_poll_start(&Args::parse_from(["mcp", "--daemon"]), true);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn client_role_gate_skips_without_panic() {
        use clap::Parser;
        assert_prepared_email_poll_start(&Args::parse_from(["mcp"]), false);
    }
}

#[cfg(feature = "channel-telegram")]
mod telegram_channel_loop_admission_tests {
    use super::*;

    #[test]
    #[serial_test::serial(config_ledger)]
    fn telegram_plan_gates_poll_and_outbox_on_backing_runtime_modes() {
        use clap::Parser;

        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("telegram-read-only.db");
        let config = RuntimeConfig {
            db_path: Some(path),
            packs: vec!["kg".to_string(), "comm".to_string()],
            ..RuntimeConfig::no_embeddings()
        };
        KhiveRuntime::new(config.clone()).expect("seed exact-current snapshot");
        #[cfg(unix)]
        freeze_snapshot_sidecars(config.db_path.as_ref().expect("db path"));
        let snapshot = KhiveRuntime::new_readonly(config).expect("open read-only snapshot");
        let server = KhiveMcpServer::new(snapshot).expect("build snapshot server");
        let daemon = Args::parse_from(["mcp", "--daemon"]);

        let admitted = channel_loop_plan(&server, &daemon);
        assert!(
            !admitted.inbound_poll,
            "Telegram getUpdates must not start when comm.ingest resolves to a read-only \
                 runtime"
        );
        assert!(
            !admitted.outbound_delivery,
            "Telegram sendMessage must not start when delivered_at cannot be durably \
                 recorded by list/update's runtime"
        );

        let writable = KhiveRuntime::memory().expect("writable runtime");
        let server = KhiveMcpServer::with_packs(writable, &["kg".to_string(), "comm".to_string()])
            .expect("build writable server");
        let admitted = channel_loop_plan(&server, &daemon);
        assert!(admitted.inbound_poll);
        assert!(admitted.outbound_delivery);
    }
}

// --- channel_poll_loop: ADR-094 lifecycle event sequencing (#623) ---

#[cfg(feature = "channel-email")]
mod channel_lifecycle_sequencing_tests {
    use super::*;
    use async_trait::async_trait;
    use chrono::{DateTime, Utc};
    use khive_channel::{Channel, ChannelEnvelope, ChannelError, ChannelRegistry};
    use khive_runtime::{KhiveRuntime, VerbRegistryBuilder};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    /// A channel whose first `poll()` fails with a backoff-eligible
    /// transport error and whose every later `poll()` succeeds — the
    /// minimal fixture needed to drive the loop through one full
    /// fail-then-recover lifecycle episode.
    struct FlakyOnceChannel {
        call_count: AtomicUsize,
    }

    #[async_trait]
    impl Channel for FlakyOnceChannel {
        fn kind(&self) -> &'static str {
            "mock"
        }

        async fn send(&self, _envelope: ChannelEnvelope) -> Result<(), ChannelError> {
            Ok(())
        }

        async fn poll(&self, _since: DateTime<Utc>) -> Result<Vec<ChannelEnvelope>, ChannelError> {
            if self.call_count.fetch_add(1, Ordering::SeqCst) == 0 {
                Err(ChannelError::Transport("synthetic connect failure".into()))
            } else {
                Ok(vec![])
            }
        }
    }

    /// In-memory `EventStore` fake that just records every appended event
    /// in append order, so the test can inspect exactly what the poll
    /// loop persisted without standing up a SQL backend.
    #[derive(Default)]
    struct FakeEventStore {
        events: Mutex<Vec<khive_storage::Event>>,
    }

    #[async_trait]
    impl khive_storage::EventStore for FakeEventStore {
        async fn append_event(
            &self,
            event: khive_storage::Event,
        ) -> khive_storage::StorageResult<()> {
            self.events.lock().unwrap().push(event);
            Ok(())
        }

        async fn append_events(
            &self,
            events: Vec<khive_storage::Event>,
        ) -> khive_storage::StorageResult<khive_storage::BatchWriteSummary> {
            let n = events.len() as u64;
            self.events.lock().unwrap().extend(events);
            Ok(khive_storage::BatchWriteSummary {
                attempted: n,
                affected: n,
                ..khive_storage::BatchWriteSummary::default()
            })
        }

        async fn get_event(
            &self,
            id: uuid::Uuid,
        ) -> khive_storage::StorageResult<Option<khive_storage::Event>> {
            Ok(self
                .events
                .lock()
                .unwrap()
                .iter()
                .find(|e| e.id == id)
                .cloned())
        }

        async fn query_events(
            &self,
            _filter: khive_storage::EventFilter,
            _page: khive_storage::PageRequest,
        ) -> khive_storage::StorageResult<khive_storage::Page<khive_storage::Event>> {
            let items = self.events.lock().unwrap().clone();
            let total = items.len() as u64;
            Ok(khive_storage::Page {
                items,
                total: Some(total),
            })
        }

        async fn count_events(
            &self,
            _filter: khive_storage::EventFilter,
        ) -> khive_storage::StorageResult<u64> {
            Ok(self.events.lock().unwrap().len() as u64)
        }

        fn preflight_event(
            &self,
            _event: &khive_storage::Event,
        ) -> khive_storage::StorageResult<()> {
            Ok(())
        }

        async fn append_events_idempotent(
            &self,
            events: Vec<khive_storage::Event>,
        ) -> khive_storage::StorageResult<khive_storage::event::IdempotentEventBatchResult>
        {
            let mut store = self.events.lock().unwrap();
            let mut rows = Vec::with_capacity(events.len());
            for event in events {
                if let Some(existing) = store.iter().find(|e| e.id == event.id) {
                    if *existing == event {
                        rows.push(
                            khive_storage::event::EventAppendDisposition::AlreadyPresentIdentical,
                        );
                    } else {
                        rows.push(khive_storage::event::EventAppendDisposition::IdentityConflict);
                    }
                } else {
                    store.push(event);
                    rows.push(khive_storage::event::EventAppendDisposition::Inserted);
                }
            }
            Ok(khive_storage::event::IdempotentEventBatchResult { rows })
        }

        fn supports_idempotent_audit_batch(&self) -> bool {
            true
        }
    }

    /// The ADR-094 lifecycle-event subsequence the sequencing test
    /// asserts on. The shared `FakeEventStore` also receives every
    /// dispatch's audit event and each `comm.heartbeat` write, so raw
    /// `store.events.len()` is not a proxy for "how many lifecycle
    /// events landed" -- it inflates far faster than the six events
    /// this test actually cares about, which is why convergence must
    /// be checked against this filtered view, not the raw count.
    fn lifecycle_sequence(store: &FakeEventStore) -> Vec<khive_types::EventKind> {
        store
            .events
            .lock()
            .unwrap()
            .iter()
            .map(|e| e.kind)
            .filter(|k| {
                matches!(
                    k,
                    khive_types::EventKind::ChannelPollStarted
                        | khive_types::EventKind::ChannelPollSucceeded
                        | khive_types::EventKind::ChannelPollFailed
                        | khive_types::EventKind::ChannelBackoffArmed
                        | khive_types::EventKind::ChannelBackoffReset
                )
            })
            .collect()
    }

    /// Drive the paused virtual clock forward in small steps, yielding
    /// after each one, until the fake store has recorded at least
    /// `target` lifecycle events (see [`lifecycle_sequence`]). A single
    /// big `advance` can outrun a timer the polled task hasn't
    /// registered yet (the task only arms its next `sleep` after
    /// cooperative scheduling lets it run back around the loop), so
    /// this steps forward repeatedly instead of guessing one jump that
    /// is simultaneously long enough to fire the next timer and short
    /// enough not to skip past it unregistered.
    ///
    /// The loop's own `comm.*` dispatches land on `spawn_blocking`
    /// (`khive-db`'s writer runs on tokio's real OS-thread blocking
    /// pool), so how many `advance`/`yield_now` rounds this needs to
    /// converge depends on real thread-pool scheduling latency, not on
    /// virtual time -- a fixed iteration count is really a proxy for
    /// real wall-clock patience, and a bigger fixed count doesn't buy
    /// more of it if the loop itself runs each round near-instantly in
    /// real time. Bounding on an actual wall-clock deadline instead
    /// gives the blocking pool as much real time as it needs under
    /// load, while still failing fast (with a clear message) if the
    /// condition is genuinely never met.
    async fn advance_until(store: &FakeEventStore, target: usize) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        loop {
            if lifecycle_sequence(store).len() >= target {
                return;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "lifecycle event sequence did not reach {target} events within 60s of \
                     wall-clock time; got {:?}",
                lifecycle_sequence(store)
            );
            tokio::time::advance(std::time::Duration::from_millis(250)).await;
            for _ in 0..10 {
                tokio::task::yield_now().await;
            }
        }
    }

    /// ADR-094 sequencing invariant (#623): a channel that fails once and
    /// then recovers must produce exactly this six-event lifecycle
    /// sequence, in this order — `query_events` in production orders on
    /// `idx_events_ns_created_id`, i.e. append order, which this fake
    /// preserves directly. Swapping any two entries (e.g. emitting
    /// `ChannelBackoffArmed` before `ChannelPollFailed`, or letting the
    /// second `ChannelPollStarted` land after `ChannelPollSucceeded`)
    /// makes this assertion fail: it is an order check, not a mere
    /// presence/count check.
    #[tokio::test(start_paused = true)]
    #[serial(config_ledger)]
    async fn channel_lifecycle_events_are_sequenced_across_a_failure_then_recovery() {
        let mut ch_registry = ChannelRegistry::new();
        ch_registry.register(Arc::new(FlakyOnceChannel {
            call_count: AtomicUsize::new(0),
        }));

        let runtime = KhiveRuntime::memory().expect("in-memory runtime");
        let mut builder = VerbRegistryBuilder::new();
        khive_runtime::PackRegistry::register_packs(
            &["kg".to_string(), "comm".to_string()],
            runtime.clone(),
            &mut builder,
        )
        .expect("register kg+comm through the factory path");
        let store = Arc::new(FakeEventStore::default());
        builder.with_event_store(store.clone());
        let registry = builder.build().expect("registry builds");

        let selected_keys = crate::serve::channel_registration::test_channel_keys(&ch_registry);
        let task = tokio::spawn(channel_poll_loop_registered(
            Arc::new(ch_registry),
            selected_keys,
            registry,
            "test-ns".to_string(),
            "actor:test".to_string(),
            tokio_util::sync::CancellationToken::new(),
        ));

        // Iteration 1 (happy-path 5s sleep elapses, poll fails, backoff
        // arms) then iteration 2 (backoff delay elapses, poll succeeds,
        // backoff resets) — six lifecycle events total.
        advance_until(&store, 6).await;

        task.abort();

        let sequence = lifecycle_sequence(&store);

        assert_eq!(
            sequence,
            vec![
                khive_types::EventKind::ChannelPollStarted,
                khive_types::EventKind::ChannelPollFailed,
                khive_types::EventKind::ChannelBackoffArmed,
                khive_types::EventKind::ChannelPollStarted,
                khive_types::EventKind::ChannelPollSucceeded,
                khive_types::EventKind::ChannelBackoffReset,
            ],
            "ADR-094 lifecycle events must be sequenced exactly as the poll \
                 loop drives them: started -> failed -> backoff armed -> \
                 started -> succeeded -> backoff reset. Got: {sequence:?}"
        );
    }

    /// Edge case: with no `EventStore` configured, the loop must run the
    /// same fail-then-recover cycle without panicking or blocking on the
    /// (absent) lifecycle-append path.
    #[tokio::test(start_paused = true)]
    async fn channel_lifecycle_events_are_a_no_op_without_an_event_store() {
        let mut ch_registry = ChannelRegistry::new();
        ch_registry.register(Arc::new(FlakyOnceChannel {
            call_count: AtomicUsize::new(0),
        }));

        let runtime = KhiveRuntime::memory().expect("in-memory runtime");
        let mut builder = VerbRegistryBuilder::new();
        khive_runtime::PackRegistry::register_packs(
            &["kg".to_string(), "comm".to_string()],
            runtime.clone(),
            &mut builder,
        )
        .expect("register kg+comm through the factory path");
        let registry = builder.build().expect("registry builds");
        assert!(
            registry.event_store().is_none(),
            "no event store was configured for this registry"
        );

        let selected_keys = crate::serve::channel_registration::test_channel_keys(&ch_registry);
        let task = tokio::spawn(channel_poll_loop_registered(
            Arc::new(ch_registry),
            selected_keys,
            registry,
            "test-ns".to_string(),
            "actor:test".to_string(),
            tokio_util::sync::CancellationToken::new(),
        ));

        // Step the paused clock through both iterations; with no store
        // configured there is no event count to converge on, so this
        // just needs to comfortably clear the failure backoff delay.
        for _ in 0..48 {
            tokio::time::advance(std::time::Duration::from_millis(250)).await;
            tokio::task::yield_now().await;
        }

        task.abort();
    }
}

/// Regression tests for issue #449's daemon wiring: the
/// poll loop must drive `cursor_get` -> `poll_page` -> every
/// `comm.ingest` -> `cursor_commit`, committing the cursor only when
/// every envelope in the page durably ingested.
#[cfg(feature = "channel-email")]
mod cursor_commit_gating_tests {
    use super::*;
    use async_trait::async_trait;
    use base64::engine::general_purpose::STANDARD as BASE64;
    use base64::Engine as _;
    use chrono::{DateTime, Utc};
    use khive_channel::{
        Channel, ChannelCheckpoint, ChannelEnvelope, ChannelError, ChannelPollPage,
        ChannelRegistry, StoredChannelCheckpoint,
    };
    use khive_runtime::{KhiveRuntime, Namespace, VerbRegistryBuilder};
    use khive_storage::types::{SqlStatement, SqlValue};
    use serde_json::json;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    const SOURCE: &str = "imap+tls:h:993:m:INBOX";

    /// The poller stores every quarantined email's original as one blob
    /// before it commits the cursor, so the channel's accepted message
    /// ceiling must fit one blob object. A larger ceiling admits a message
    /// whose quarantine `blob.put` refuses on every poll.
    #[test]
    fn email_message_ceiling_fits_one_blob_object() {
        assert_eq!(
            khive_channel_email::config::MAX_IMAP_MESSAGE_BYTES as u64,
            khive_storage::blob::MAX_BLOB_WHOLE_BYTES
        );
    }

    /// The poll loop stores inbound rows under its landing actor, so the
    /// stored mailbox is read through that owner. `None` reads as the
    /// anonymous caller.
    async fn list_messages_as(
        registry: &khive_runtime::VerbRegistry,
        namespace: &str,
        actor_id: Option<&str>,
    ) -> Vec<serde_json::Value> {
        registry
            .dispatch_with_identity(
                "list",
                json!({"namespace": namespace, "kind": "message", "limit": 50}),
                Some(khive_runtime::RequestIdentity {
                    namespace: namespace.to_string(),
                    actor_id: actor_id.map(str::to_string),
                    ..Default::default()
                }),
            )
            .await
            .expect("list must succeed")["items"]
            .as_array()
            .expect("list returns an items envelope")
            .clone()
    }

    /// First `poll_page` call returns one message that ingests cleanly
    /// and one that permanently fails `comm.ingest` validation (empty
    /// content) -- simulating a partial-page ingest failure. Every
    /// subsequent call returns only the message that already succeeded,
    /// mirroring the daemon's next-poll re-delivery of the whole
    /// unresolved page. Each call's observed checkpoint is recorded
    /// (rather than asserted inline, since a panic inside a
    /// `tokio::spawn`ed task is otherwise silently swallowed by
    /// `task.abort()`) so the test body can assert on it after the loop
    /// task is done.
    struct PartialFailureChannel {
        call_count: AtomicUsize,
        observed_checkpoints: Arc<Mutex<Vec<Option<StoredChannelCheckpoint>>>>,
    }

    #[async_trait]
    impl Channel for PartialFailureChannel {
        fn kind(&self) -> &'static str {
            "mock"
        }

        async fn send(&self, _envelope: ChannelEnvelope) -> Result<(), ChannelError> {
            Ok(())
        }

        async fn poll(&self, _since: DateTime<Utc>) -> Result<Vec<ChannelEnvelope>, ChannelError> {
            panic!("the daemon poll loop must call poll_page, not poll");
        }

        async fn poll_page(
            &self,
            _since: DateTime<Utc>,
            checkpoint: Option<&StoredChannelCheckpoint>,
        ) -> Result<ChannelPollPage, ChannelError> {
            let call = self.call_count.fetch_add(1, Ordering::SeqCst);
            self.observed_checkpoints
                .lock()
                .unwrap()
                .push(checkpoint.cloned());
            let good = ChannelEnvelope::new(
                "email:sender@example.com",
                "email:me@example.com",
                "good body",
            )
            .with_external_id("imap:h:1:1");

            if call == 0 {
                let bad =
                    ChannelEnvelope::new("email:sender@example.com", "email:me@example.com", "");
                Ok(ChannelPollPage {
                    envelopes: vec![good, bad],
                    next_checkpoint: Some(ChannelCheckpoint {
                        source: SOURCE.to_string(),
                        generation: 1,
                        high_water: Some(2),
                    }),
                })
            } else {
                Ok(ChannelPollPage {
                    envelopes: vec![good],
                    next_checkpoint: Some(ChannelCheckpoint {
                        source: SOURCE.to_string(),
                        generation: 1,
                        high_water: Some(1),
                    }),
                })
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn partial_ingest_failure_does_not_advance_cursor_and_dedup_prevents_double_store() {
        let observed_checkpoints = Arc::new(Mutex::new(Vec::new()));
        let mut ch_registry = ChannelRegistry::new();
        ch_registry.register(Arc::new(PartialFailureChannel {
            call_count: AtomicUsize::new(0),
            observed_checkpoints: observed_checkpoints.clone(),
        }));

        let runtime = KhiveRuntime::memory().expect("in-memory runtime");
        let mut builder = VerbRegistryBuilder::new();
        khive_runtime::PackRegistry::register_packs(
            &["kg".to_string(), "comm".to_string()],
            runtime.clone(),
            &mut builder,
        )
        .expect("register kg+comm through the factory path");
        let registry = builder.build().expect("registry builds");

        let selected_keys = crate::serve::channel_registration::test_channel_keys(&ch_registry);
        let task = tokio::spawn(channel_poll_loop_registered(
            Arc::new(ch_registry),
            selected_keys,
            registry.clone(),
            "local".to_string(),
            "actor:test".to_string(),
            tokio_util::sync::CancellationToken::new(),
        ));

        // Three happy-path 5s ticks: the first drives the partial-failure
        // page, the second drives the retry the fix must produce, and the
        // third observes the checkpoint the retry committed -- proving
        // the retry's `comm.ingest` (and its dedup) actually completed and
        // was durably persisted, not merely that a second `poll_page` call
        // was made while the retry was still in flight. Poll for that
        // directly (rather than blindly running a fixed number of ticks)
        // and bound the wait by a real wall-clock deadline, not a
        // virtual-time/iteration budget -- the loop's `comm.*` dispatches
        // land on `spawn_blocking`'s real OS-thread pool, so how many
        // advance/yield rounds this needs depends on real thread-pool
        // scheduling latency, which a fixed count cannot account for
        // under load.
        let expected_committed_checkpoint = ChannelCheckpoint {
            source: SOURCE.to_string(),
            generation: 1,
            high_water: Some(1),
        };
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        loop {
            if observed_checkpoints
                .lock()
                .unwrap()
                .get(2)
                .is_some_and(|c| {
                    c.as_ref().map(|stored| &stored.checkpoint)
                        == Some(&expected_committed_checkpoint)
                })
            {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the retry must have committed its checkpoint (observable on the \
                     third poll_page call) within 60s of wall-clock time: {:?}",
                observed_checkpoints.lock().unwrap()
            );
            tokio::time::advance(std::time::Duration::from_secs(5)).await;
            for _ in 0..20 {
                tokio::task::yield_now().await;
            }
        }
        task.abort();

        let calls = observed_checkpoints.lock().unwrap().clone();
        assert!(
            calls.len() >= 3,
            "the loop must have retried and then re-polled with the retry's \
                 committed checkpoint: {calls:?}"
        );
        assert!(
            calls[0].is_none(),
            "the first poll must see no persisted checkpoint"
        );
        assert!(
            calls[1].is_none(),
            "the cursor must NOT have advanced past the partially-failed page \
                 -- the retry must still see no committed checkpoint: {calls:?}"
        );
        assert_eq!(
            calls[2].as_ref().map(|stored| &stored.checkpoint),
            Some(&expected_committed_checkpoint),
            "the third poll must observe the checkpoint the retry committed, \
                 proving the retry's comm.ingest (and its dedup) actually completed: \
                 {calls:?}"
        );

        let notes = list_messages_as(&registry, "local", Some("actor:test")).await;
        for other in [None, Some("actor:other")] {
            assert!(
                list_messages_as(&registry, "local", other).await.is_empty(),
                "a caller other than the landing actor must not list its mailbox: {other:?}"
            );
        }
        let matching: Vec<_> = notes
            .iter()
            .filter(|n| {
                n.get("properties")
                    .and_then(|p| p.get("external_id"))
                    .and_then(|v| v.as_str())
                    == Some("imap:h:1:1")
            })
            .collect();
        assert_eq!(
            matching.len(),
            1,
            "the message that succeeded on the failed page must not be \
                 double-stored once the retry re-delivers the whole page: {notes:?}"
        );
    }

    /// The same page on every poll until a checkpoint at its high-water (3)
    /// is committed, then an empty page. Each call's checkpoint is recorded
    /// for the test body, as in `PartialFailureChannel`.
    struct HeldPageChannel {
        kind: &'static str,
        limit: Option<usize>,
        page: fn() -> Vec<ChannelEnvelope>,
        observed_checkpoints: Arc<Mutex<Vec<Option<StoredChannelCheckpoint>>>>,
    }

    #[async_trait]
    impl Channel for HeldPageChannel {
        fn kind(&self) -> &'static str {
            self.kind
        }

        fn quarantine_retention_limit(&self) -> Option<usize> {
            self.limit
        }

        async fn send(&self, _envelope: ChannelEnvelope) -> Result<(), ChannelError> {
            Ok(())
        }

        async fn poll(&self, _since: DateTime<Utc>) -> Result<Vec<ChannelEnvelope>, ChannelError> {
            panic!("the daemon poll loop must call poll_page, not poll");
        }

        async fn poll_page(
            &self,
            _since: DateTime<Utc>,
            checkpoint: Option<&StoredChannelCheckpoint>,
        ) -> Result<ChannelPollPage, ChannelError> {
            self.observed_checkpoints
                .lock()
                .unwrap()
                .push(checkpoint.cloned());
            if checkpoint.is_some_and(|stored| stored.checkpoint.high_water == Some(3)) {
                return Ok(ChannelPollPage {
                    envelopes: vec![],
                    next_checkpoint: None,
                });
            }
            Ok(ChannelPollPage {
                envelopes: (self.page)(),
                next_checkpoint: Some(ChannelCheckpoint {
                    source: SOURCE.to_string(),
                    generation: 1,
                    high_water: Some(3),
                }),
            })
        }
    }

    /// Three messages; the middle one has empty content, which `comm.ingest`
    /// refuses as `InvalidInput` (an `Unknown` failure) on every attempt.
    fn page_with_refused_middle(middle_external_id: Option<&str>) -> Vec<ChannelEnvelope> {
        let message = |external_id: &str, content: &str| {
            ChannelEnvelope::new("email:sender@example.com", "email:me@example.com", content)
                .with_external_id(external_id)
        };
        let mut middle =
            ChannelEnvelope::new("email:sender@example.com", "email:me@example.com", "");
        if let Some(external_id) = middle_external_id {
            middle = middle.with_external_id(external_id);
        }
        vec![
            message("imap:h:1:1", "first body"),
            middle,
            message("imap:h:1:3", "third body"),
        ]
    }

    /// kg plus comm with the channel-ingest capability and no blob pack, so
    /// a `blob.put` of a quarantined original is refused.
    fn kg_comm_registry() -> khive_runtime::VerbRegistry {
        let runtime = KhiveRuntime::memory().expect("in-memory runtime");
        let mut builder = VerbRegistryBuilder::new();
        builder.register(khive_pack_kg::KgPack::new(runtime.clone()));
        builder.register(
            khive_pack_comm::CommPack::new_with_channel_ingest_capability(
                runtime.clone(),
                khive_runtime::ChannelIngestCapability::grant_for_direct_composition(),
            ),
        );
        builder.build().expect("registry builds")
    }

    /// Run the poll loop over `channel` until `done` holds for the recorded
    /// checkpoints, bounded by wall-clock time (the `comm.*` dispatches run on
    /// the blocking pool, so a fixed tick budget cannot bound them).
    async fn poll_until(
        registry: &khive_runtime::VerbRegistry,
        channel: HeldPageChannel,
        done: impl Fn(&[Option<StoredChannelCheckpoint>]) -> bool,
        what: &str,
    ) -> Vec<Option<StoredChannelCheckpoint>> {
        let observed = channel.observed_checkpoints.clone();
        let mut ch_registry = ChannelRegistry::new();
        ch_registry.register(Arc::new(channel));
        let selected_keys = crate::serve::channel_registration::test_channel_keys(&ch_registry);
        let task = tokio::spawn(channel_poll_loop_registered(
            Arc::new(ch_registry),
            selected_keys,
            registry.clone(),
            "test-ns".to_string(),
            "actor:test".to_string(),
            tokio_util::sync::CancellationToken::new(),
        ));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        loop {
            if done(&observed.lock().unwrap()) {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "{what} within 60s of wall-clock time: {:?}",
                observed.lock().unwrap()
            );
            tokio::time::advance(std::time::Duration::from_secs(5)).await;
            for _ in 0..20 {
                tokio::task::yield_now().await;
            }
        }
        let calls = observed.lock().unwrap().clone();
        task.abort();
        calls
    }

    fn committed_at_page_end(call: &Option<StoredChannelCheckpoint>) -> bool {
        call.as_ref()
            .is_some_and(|stored| stored.checkpoint.high_water == Some(3))
    }

    async fn heartbeat_row(
        registry: &khive_runtime::VerbRegistry,
        kind: &str,
    ) -> serde_json::Value {
        let health = registry
            .dispatch("comm.health", json!({}))
            .await
            .expect("health succeeds");
        health["channels"]
            .as_array()
            .expect("channels array")
            .iter()
            .find(|channel| channel["channel_kind"] == kind)
            .cloned()
            .unwrap_or_else(|| panic!("no heartbeat row for {kind}: {health}"))
    }

    fn messages_with_external_id<'a>(
        notes: &'a [serde_json::Value],
        external_id: &str,
    ) -> Vec<&'a serde_json::Value> {
        notes
            .iter()
            .filter(|note| note["properties"]["external_id"].as_str() == Some(external_id))
            .collect()
    }

    /// A message `comm.ingest` refuses on every poll holds its page for four
    /// polls and is quarantined on the fifth, after which the page commits at
    /// its high-water and its neighbours are recorded exactly once.
    #[tokio::test(start_paused = true)]
    async fn refused_message_is_quarantined_on_its_fifth_failed_poll_and_the_page_commits() {
        let registry = kg_comm_registry();
        let calls = poll_until(
            &registry,
            HeldPageChannel {
                kind: "mock_held",
                limit: Some(0),
                page: || page_with_refused_middle(Some("imap:h:1:2")),
                observed_checkpoints: Arc::default(),
            },
            |calls| calls.iter().any(committed_at_page_end),
            "the page must commit once its refused message reaches the bound",
        )
        .await;

        let first_commit = calls
            .iter()
            .position(committed_at_page_end)
            .expect("a committed checkpoint was observed");
        assert_eq!(
            first_commit,
            usize::from(HOLD_QUARANTINE_THRESHOLD),
            "polls 1-4 hold, poll 5 quarantines and commits, poll 6 observes it: {calls:?}"
        );
        assert!(
            calls[..first_commit].iter().all(Option::is_none),
            "no checkpoint may commit while the message holds: {calls:?}"
        );

        let notes = list_messages_as(&registry, "test-ns", Some("actor:test")).await;
        assert_eq!(
            messages_with_external_id(&notes, "imap:h:1:1").len(),
            1,
            "{notes:?}"
        );
        assert_eq!(
            messages_with_external_id(&notes, "imap:h:1:3").len(),
            1,
            "{notes:?}"
        );
        let quarantined = messages_with_external_id(&notes, "imap:h:1:2");
        assert_eq!(
            quarantined.len(),
            1,
            "exactly one record of the refused message: {notes:?}"
        );
        let props = &quarantined[0]["properties"];
        assert_eq!(props["quarantined"], "true");
        assert_eq!(props["from_actor"], "mock_held:quarantine");
        assert_eq!(props["quarantine_classification"], "unknown");
        assert_eq!(props["quarantine_failed_polls"], "5");

        let heartbeat = heartbeat_row(&registry, "mock_held").await;
        assert_eq!(heartbeat["consecutive_held_polls"], 0, "{heartbeat}");
        assert!(heartbeat["last_held_at"].is_string(), "{heartbeat}");
        assert!(
            heartbeat["last_quarantined_after_hold_at"].is_string(),
            "{heartbeat}"
        );
    }

    /// Control arm for the test above: the same page whose refused message
    /// has no external id cannot be counted, so its bound never applies. The
    /// cursor holds on every poll and the heartbeat counts every held poll.
    #[tokio::test(start_paused = true)]
    async fn refused_message_without_an_external_id_holds_the_page_on_every_poll() {
        let registry = kg_comm_registry();
        let calls = poll_until(
            &registry,
            HeldPageChannel {
                kind: "mock_unbounded",
                limit: Some(0),
                page: || page_with_refused_middle(None),
                observed_checkpoints: Arc::default(),
            },
            |calls| calls.len() >= 8,
            "the loop must poll eight times",
        )
        .await;
        assert!(
            calls.iter().all(Option::is_none),
            "an uncountable refusal must hold the page: {calls:?}"
        );

        let notes = list_messages_as(&registry, "test-ns", Some("actor:test")).await;
        assert!(
            notes
                .iter()
                .all(|note| note["properties"]["quarantined"].is_null()),
            "nothing is quarantined: {notes:?}"
        );
        let heartbeat = heartbeat_row(&registry, "mock_unbounded").await;
        assert!(
            heartbeat["consecutive_held_polls"].as_u64() >= Some(7),
            "the seven polls before the eighth each held: {heartbeat}"
        );
        assert_eq!(heartbeat["held_messages"], 1, "{heartbeat}");
    }

    /// A gate-quarantined email whose original cannot be stored holds its
    /// page under the same bound, then is recorded without the original,
    /// naming why, and the page commits.
    #[tokio::test(start_paused = true)]
    async fn unstorable_quarantined_original_is_recorded_without_it_after_the_bound() {
        let registry = kg_comm_registry();
        let calls = poll_until(
            &registry,
            HeldPageChannel {
                kind: "email",
                limit: None,
                page: || {
                    let mut envelope = ChannelEnvelope::new(
                        "email:quarantine",
                        "email:maintainer@example.com",
                        "untrusted body",
                    )
                    .with_external_id("imap:h:account:11:4")
                    .with_quarantine_replay(
                        b"raw original".to_vec(),
                        "email:maintainer@example.com",
                    );
                    envelope
                        .metadata
                        .insert("quarantined".to_string(), "true".to_string());
                    envelope
                        .metadata
                        .insert("quarantine_reason".to_string(), "off-allowlist".to_string());
                    vec![envelope]
                },
                observed_checkpoints: Arc::default(),
            },
            |calls| calls.iter().any(committed_at_page_end),
            "the page must commit once the original's failures reach the bound",
        )
        .await;
        let first_commit = calls
            .iter()
            .position(committed_at_page_end)
            .expect("a committed checkpoint was observed");
        assert_eq!(
            first_commit,
            usize::from(HOLD_QUARANTINE_THRESHOLD),
            "{calls:?}"
        );
        assert!(
            calls[..first_commit].iter().all(Option::is_none),
            "{calls:?}"
        );

        let notes = list_messages_as(&registry, "test-ns", Some("actor:test")).await;
        let recorded = messages_with_external_id(&notes, "imap:h:account:11:4");
        assert_eq!(recorded.len(), 1, "{notes:?}");
        let props = &recorded[0]["properties"];
        assert_eq!(props["quarantined"], "true");
        assert_eq!(props["quarantine_original_retained"], "false");
        assert_eq!(
            props["quarantine_original_not_retained_reason"],
            "original-store-failed"
        );
        assert!(
            props["quarantine_original_error"]
                .as_str()
                .is_some_and(|error| error.contains("blob.put")),
            "{props}"
        );
        assert_eq!(props["quarantine_failed_polls"], "5");
        assert!(props.get("quarantine_content_ref").is_none(), "{props}");

        let heartbeat = heartbeat_row(&registry, "email").await;
        assert!(
            heartbeat["last_quarantined_after_hold_at"].is_string(),
            "{heartbeat}"
        );
    }

    /// Stands in for the blob pack with a `blob.put` that answers with a
    /// reference `comm.ingest` refuses, so the quarantine record that carries
    /// it is refused and the record without it is not.
    struct UnusableRefBlobPack;

    impl khive_types::Pack for UnusableRefBlobPack {
        const NAME: &'static str = "blob";
        const NOTE_KINDS: &'static [&'static str] = &[];
        const ENTITY_KINDS: &'static [&'static str] = &[];
        const HANDLERS: &'static [khive_runtime::HandlerDef] = &[khive_runtime::HandlerDef {
            name: "blob.put",
            description: "answer with an unusable content reference",
            visibility: khive_runtime::Visibility::Verb,
            category: khive_runtime::VerbCategory::Directive,
            params: &[],
        }];
    }

    #[async_trait]
    impl khive_runtime::PackRuntime for UnusableRefBlobPack {
        fn name(&self) -> &str {
            <Self as khive_types::Pack>::NAME
        }
        fn note_kinds(&self) -> &'static [&'static str] {
            <Self as khive_types::Pack>::NOTE_KINDS
        }
        fn entity_kinds(&self) -> &'static [&'static str] {
            <Self as khive_types::Pack>::ENTITY_KINDS
        }
        fn handlers(&self) -> &'static [khive_runtime::HandlerDef] {
            <Self as khive_types::Pack>::HANDLERS
        }
        async fn dispatch(
            &self,
            verb: &str,
            _params: serde_json::Value,
            _registry: &khive_runtime::VerbRegistry,
            _token: &khive_runtime::NamespaceToken,
        ) -> Result<serde_json::Value, khive_runtime::RuntimeError> {
            assert_eq!(verb, "blob.put");
            Ok(json!({"content_ref": "not-a-content-reference"}))
        }
    }

    /// A quarantine record refused only for its original's reference is
    /// written without it; with no comm pack nothing can be written, which
    /// is the only case that still holds the page.
    #[tokio::test]
    async fn quarantine_record_refused_for_its_reference_is_written_without_it() {
        let runtime = KhiveRuntime::memory().expect("in-memory runtime");
        let mut builder = VerbRegistryBuilder::new();
        builder.register(khive_pack_kg::KgPack::new(runtime.clone()));
        builder.register(
            khive_pack_comm::CommPack::new_with_channel_ingest_capability(
                runtime.clone(),
                khive_runtime::ChannelIngestCapability::grant_for_direct_composition(),
            ),
        );
        builder.register(UnusableRefBlobPack);
        let registry = builder.build().expect("registry builds");
        let envelope = ChannelEnvelope::new(
            "email:maintainer@example.com",
            "email:mailbox@example.com",
            "refused body",
        )
        .with_external_id("imap:h:refused:11:21")
        .with_quarantine_replay(b"original".to_vec(), "email:maintainer@example.com");
        let classification = khive_runtime::ChannelIngestFailureClass::Unknown {
            reason: "InvalidInput",
        };

        quarantine_channel_ingest_failure(
            &registry,
            "test-ns",
            "email",
            "email",
            Some("actor:test"),
            &envelope,
            classification,
            Some(5),
            None,
        )
        .await
        .expect("the record without the reference is written");

        let notes = list_messages_as(&registry, "test-ns", Some("actor:test")).await;
        let recorded = messages_with_external_id(&notes, "imap:h:refused:11:21");
        assert_eq!(recorded.len(), 1, "{notes:?}");
        let props = &recorded[0]["properties"];
        assert_eq!(props["quarantined"], "true");
        assert_eq!(props["quarantine_original_retained"], "false");
        assert_eq!(
            props["quarantine_original_not_retained_reason"],
            "quarantine-write-failed"
        );
        assert!(
            props["quarantine_original_error"]
                .as_str()
                .is_some_and(|error| error.contains("quarantine_content_ref")),
            "{props}"
        );
        assert_eq!(props["quarantine_failed_polls"], "5");
        assert!(props.get("quarantine_content_ref").is_none(), "{props}");

        let mut builder = VerbRegistryBuilder::new();
        builder.register(khive_pack_kg::KgPack::new(runtime.clone()));
        builder.register(UnusableRefBlobPack);
        let without_comm = builder.build().expect("registry builds");
        quarantine_channel_ingest_failure(
            &without_comm,
            "test-ns",
            "email",
            "email",
            Some("actor:test"),
            &envelope,
            classification,
            Some(5),
            None,
        )
        .await
        .expect_err("with no store that can write the record, the page must hold");
    }

    /// A channel whose every `poll_page` call returns an empty page with
    /// a `next_checkpoint` that `comm.cursor_commit` itself rejects
    /// (`generation: 0` is outside its documented `1..=i64::MAX` range).
    /// Exercises the daemon's `commit_channel_cursor`-`Err` branch
    /// (issue #449): every other test in this module drives
    /// a `cursor_get` failure or a `comm.ingest` failure, never a
    /// rejected commit itself, so that branch was otherwise dead from
    /// this suite's perspective.
    struct CommitRejectedChannel {
        call_count: AtomicUsize,
    }

    #[async_trait]
    impl Channel for CommitRejectedChannel {
        fn kind(&self) -> &'static str {
            "mock_commit_rejected"
        }

        async fn send(&self, _envelope: ChannelEnvelope) -> Result<(), ChannelError> {
            Ok(())
        }

        async fn poll(&self, _since: DateTime<Utc>) -> Result<Vec<ChannelEnvelope>, ChannelError> {
            panic!("the daemon poll loop must call poll_page, not poll");
        }

        async fn poll_page(
            &self,
            _since: DateTime<Utc>,
            _checkpoint: Option<&StoredChannelCheckpoint>,
        ) -> Result<ChannelPollPage, ChannelError> {
            self.call_count.fetch_add(1, Ordering::SeqCst);
            Ok(ChannelPollPage {
                envelopes: vec![],
                next_checkpoint: Some(ChannelCheckpoint {
                    source: SOURCE.to_string(),
                    generation: 0,
                    high_water: Some(1),
                }),
            })
        }
    }

    #[tokio::test(start_paused = true)]
    async fn rejected_cursor_commit_leaves_no_committed_checkpoint() {
        let channel = Arc::new(CommitRejectedChannel {
            call_count: AtomicUsize::new(0),
        });
        let mut ch_registry = ChannelRegistry::new();
        ch_registry.register(channel.clone());

        let runtime = KhiveRuntime::memory().expect("in-memory runtime");
        let mut builder = VerbRegistryBuilder::new();
        khive_runtime::PackRegistry::register_packs(
            &["kg".to_string(), "comm".to_string()],
            runtime.clone(),
            &mut builder,
        )
        .expect("register kg+comm through the factory path");
        let registry = builder.build().expect("registry builds");

        let selected_keys = crate::serve::channel_registration::test_channel_keys(&ch_registry);
        let task = tokio::spawn(channel_poll_loop_registered(
            Arc::new(ch_registry),
            selected_keys,
            registry.clone(),
            "test-ns".to_string(),
            "actor:test".to_string(),
            tokio_util::sync::CancellationToken::new(),
        ));

        // Wait for at least two poll_page calls (deterministic condition
        // on the channel's own call counter, not a fixed tick budget):
        // the second call proves the loop went all the way around after
        // the first call's rejected commit, giving that commit's async
        // dispatch chain every chance to finish before asserting on its
        // durable effect. Bounded on real wall-clock time, not virtual
        // time, since the underlying `comm.*` dispatches land on
        // `spawn_blocking`'s real OS-thread pool.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        loop {
            if channel.call_count.load(Ordering::SeqCst) >= 2 {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "poll_page was not called at least twice within 60s of wall-clock time"
            );
            tokio::time::advance(std::time::Duration::from_millis(250)).await;
            for _ in 0..10 {
                tokio::task::yield_now().await;
            }
        }
        task.abort();

        let restored =
            load_channel_cursor(&registry, "mock_commit_rejected", "mock_commit_rejected")
                .await
                .expect("cursor_get must succeed");
        assert!(
            restored.is_none(),
            "a rejected cursor_commit must not leave a committed checkpoint: {restored:?}"
        );
    }

    /// A channel whose one and only `poll_page` call returns a single
    /// quarantine-shaped envelope -- exactly the field shape
    /// `EmailChannel::disposition` produces for a permanently
    /// unparseable UID (see
    /// `khive-channel-email`'s
    /// `poll_page_malformed_uid_produces_a_stable_external_id_and_quarantine_metadata`) --
    /// so this test can drive it through the daemon's real
    /// `comm.ingest` call and query the durably persisted note.
    struct QuarantineOnceChannel {
        envelope: Mutex<Option<ChannelEnvelope>>,
    }

    struct EmailOnceChannel {
        envelope: Mutex<Option<ChannelEnvelope>>,
    }

    #[async_trait]
    impl Channel for EmailOnceChannel {
        fn kind(&self) -> &'static str {
            "email"
        }

        async fn send(&self, _envelope: ChannelEnvelope) -> Result<(), ChannelError> {
            Ok(())
        }

        async fn poll(&self, _since: DateTime<Utc>) -> Result<Vec<ChannelEnvelope>, ChannelError> {
            panic!("the daemon poll loop must call poll_page, not poll");
        }

        async fn poll_page(
            &self,
            _since: DateTime<Utc>,
            _checkpoint: Option<&StoredChannelCheckpoint>,
        ) -> Result<ChannelPollPage, ChannelError> {
            let Some(envelope) = self.envelope.lock().unwrap().take() else {
                return Ok(ChannelPollPage {
                    envelopes: vec![],
                    next_checkpoint: None,
                });
            };
            Ok(ChannelPollPage {
                envelopes: vec![envelope],
                next_checkpoint: Some(ChannelCheckpoint {
                    source: SOURCE.to_string(),
                    generation: 11,
                    high_water: Some(7),
                }),
            })
        }
    }

    #[async_trait]
    impl Channel for QuarantineOnceChannel {
        fn kind(&self) -> &'static str {
            "mock_quarantine"
        }

        async fn send(&self, _envelope: ChannelEnvelope) -> Result<(), ChannelError> {
            Ok(())
        }

        async fn poll(&self, _since: DateTime<Utc>) -> Result<Vec<ChannelEnvelope>, ChannelError> {
            panic!("the daemon poll loop must call poll_page, not poll");
        }

        async fn poll_page(
            &self,
            _since: DateTime<Utc>,
            _checkpoint: Option<&StoredChannelCheckpoint>,
        ) -> Result<ChannelPollPage, ChannelError> {
            let Some(envelope) = self.envelope.lock().unwrap().take() else {
                return Ok(ChannelPollPage {
                    envelopes: vec![],
                    next_checkpoint: None,
                });
            };
            Ok(ChannelPollPage {
                envelopes: vec![envelope],
                next_checkpoint: Some(ChannelCheckpoint {
                    source: SOURCE.to_string(),
                    generation: 9,
                    high_water: Some(1),
                }),
            })
        }
    }

    /// khive #449 follow-up: the connector- and
    /// channel-level poison-UID tests prove a malformed message becomes
    /// a quarantine-shaped `ChannelEnvelope`, but neither proves the
    /// daemon actually turns that into a durable, queryable record.
    /// Drives a quarantine envelope through the real `channel_poll_loop`
    /// -> `comm.ingest` path and queries the stored note back out,
    /// asserting its stable external ID and quarantine metadata
    /// persisted exactly -- and that the cursor committed, since a
    /// quarantine envelope must durably ingest like any other message.
    #[tokio::test(start_paused = true)]
    async fn malformed_message_durably_quarantines_with_stable_external_id_and_metadata() {
        let mut envelope = ChannelEnvelope::new(
            "email:quarantine",
            "email:maintainer@example.com",
            "(khive: IMAP message UID 1 could not be parsed and was quarantined)",
        )
        .with_external_id("imap:h:9:1");
        envelope
            .metadata
            .insert("quarantined".to_string(), "true".to_string());
        envelope
            .metadata
            .insert("quarantine_reason".to_string(), "missing-body".to_string());

        let mut ch_registry = ChannelRegistry::new();
        ch_registry.register(Arc::new(QuarantineOnceChannel {
            envelope: Mutex::new(Some(envelope)),
        }));

        let runtime = KhiveRuntime::memory().expect("in-memory runtime");
        let mut builder = VerbRegistryBuilder::new();
        khive_runtime::PackRegistry::register_packs(
            &["kg".to_string(), "comm".to_string()],
            runtime.clone(),
            &mut builder,
        )
        .expect("register kg+comm through the factory path");
        let registry = builder.build().expect("registry builds");

        let selected_keys = crate::serve::channel_registration::test_channel_keys(&ch_registry);
        let task = tokio::spawn(channel_poll_loop_registered(
            Arc::new(ch_registry),
            selected_keys,
            registry.clone(),
            "local".to_string(),
            "actor:test".to_string(),
            tokio_util::sync::CancellationToken::new(),
        ));

        for _ in 0..2000 {
            let restored = load_channel_cursor(&registry, "mock_quarantine", "mock_quarantine")
                .await
                .expect("cursor_get must succeed");
            if restored.is_some() {
                break;
            }
            tokio::time::advance(std::time::Duration::from_millis(250)).await;
            for _ in 0..10 {
                tokio::task::yield_now().await;
            }
        }
        task.abort();

        let restored = load_channel_cursor(&registry, "mock_quarantine", "mock_quarantine")
            .await
            .expect("cursor_get must succeed")
            .expect(
                "the cursor must have committed -- a quarantine envelope must ingest \
                     durably like any other message",
            );
        assert_eq!(restored.checkpoint.high_water, Some(1));

        let notes = list_messages_as(&registry, "local", Some("actor:test")).await;
        let quarantined = notes
            .iter()
            .find(|n| {
                n.get("properties")
                    .and_then(|p| p.get("external_id"))
                    .and_then(|v| v.as_str())
                    == Some("imap:h:9:1")
            })
            .expect(
                "the quarantined message must be durably queryable by its stable \
                         external_id, not just held as an intermediate value",
            );

        let props = quarantined
            .get("properties")
            .expect("stored note must carry properties");
        assert_eq!(
            props.get("quarantined").and_then(|v| v.as_str()),
            Some("true"),
            "durable quarantine metadata must survive comm.ingest: {props:?}"
        );
        assert_eq!(
            props.get("quarantine_reason").and_then(|v| v.as_str()),
            Some("missing-body"),
            "the quarantine reason must survive comm.ingest: {props:?}"
        );
        assert_eq!(
            props.get("channel_slug").and_then(|v| v.as_str()),
            Some("mock_quarantine"),
            "the poll loop must persist the exact channel identity used by comm.health"
        );

        let health = registry
            .dispatch("comm.health", json!({}))
            .await
            .expect("health succeeds after a quarantined poll");
        let channel = health["channels"]
            .as_array()
            .expect("channels array")
            .iter()
            .find(|channel| channel["channel_slug"] == "mock_quarantine")
            .expect("mock quarantine heartbeat");
        assert_eq!(channel["consecutive_failures"].as_u64(), Some(0));
        assert_eq!(channel["stalled"].as_bool(), Some(false));
        assert_eq!(channel["quarantined_count"].as_u64(), Some(1));
        assert_eq!(health["quarantined_count"].as_u64(), Some(1));
    }

    #[tokio::test(start_paused = true)]
    async fn first_time_email_quarantine_roots_exact_original_before_cursor_commit() {
        const ORIGINAL_BYTES: &[u8] = b"From: forged@example.com\r\n\
                To: maintainer@example.com\r\n\
                X-Original: \xff\x00\r\n\
                \r\n\
                untrusted body\r\n";
        const EXTERNAL_ID: &str = "imap:h:account:11:8";
        let mut envelope = ChannelEnvelope::new(
            "email:quarantine",
            "email:maintainer@example.com",
            "untrusted body",
        )
        .with_external_id(EXTERNAL_ID)
        .with_legacy_external_id("imap:h:11:8")
        .with_quarantine_replay(ORIGINAL_BYTES.to_vec(), "email:maintainer@example.com");
        envelope
            .metadata
            .insert("quarantined".to_string(), "true".to_string());
        envelope
            .metadata
            .insert("quarantine_reason".to_string(), "off-allowlist".to_string());
        envelope.metadata.insert(
            "quarantine_claimed_from".to_string(),
            "forged@example.com".to_string(),
        );

        let mut ch_registry = ChannelRegistry::new();
        ch_registry.register(Arc::new(EmailOnceChannel {
            envelope: Mutex::new(Some(envelope)),
        }));

        let blob_dir = tempfile::tempdir().expect("blob tempdir");
        let blob_store = khive_db::stores::blob::FsBlobStore::new(blob_dir.path().to_path_buf(), 0)
            .expect("fs blob store");
        let runtime = KhiveRuntime::memory().expect("in-memory runtime");
        runtime
            .install_blob_store(Arc::new(blob_store))
            .expect("install blob store");
        let mut builder = VerbRegistryBuilder::new();
        builder.register(khive_pack_kg::KgPack::new(runtime.clone()));
        builder.register(
            khive_pack_comm::CommPack::new_with_channel_ingest_capability(
                runtime.clone(),
                khive_runtime::ChannelIngestCapability::grant_for_direct_composition(),
            ),
        );
        builder.register(khive_pack_blob::BlobPack::new(runtime.clone()));
        let registry = builder.build().expect("registry");

        let selected_keys = crate::serve::channel_registration::test_channel_keys(&ch_registry);
        let task = tokio::spawn(channel_poll_loop_registered(
            Arc::new(ch_registry),
            selected_keys,
            registry.clone(),
            "test-ns".to_string(),
            "actor:test".to_string(),
            tokio_util::sync::CancellationToken::new(),
        ));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        loop {
            let restored = load_channel_cursor(&registry, "email", "email")
                .await
                .expect("cursor_get must succeed");
            if restored
                .as_ref()
                .is_some_and(|stored| stored.checkpoint.high_water == Some(7))
            {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "first-time quarantine must attach its original and advance the cursor"
            );
            tokio::time::advance(std::time::Duration::from_millis(250)).await;
            for _ in 0..10 {
                tokio::task::yield_now().await;
            }
        }
        task.abort();

        let notes = list_messages_as(&registry, "test-ns", Some("actor:test")).await;
        assert_eq!(notes.len(), 1, "one first-time quarantine note");
        let quarantined = &notes[0];
        let props = &quarantined["properties"];
        assert_eq!(props["external_id"], EXTERNAL_ID);
        assert_eq!(props["from_actor"], "email:quarantine");
        assert_eq!(props["quarantined"], "true");
        assert_eq!(props["quarantine_reason"], "off-allowlist");
        assert_eq!(props["quarantine_claimed_from"], "forged@example.com");
        assert!(props.get("quarantine_classification").is_none());
        let content_ref = props["quarantine_content_ref"]
            .as_str()
            .expect("first-time quarantine original reference");
        let note_id = quarantined["id"]
            .as_str()
            .expect("quarantine note id")
            .parse::<uuid::Uuid>()
            .expect("quarantine note UUID");
        let owner = runtime
            .attachments()
            .expect("main attachment store")
            .get_attachment(note_id, "quarantine-original")
            .await
            .expect("attachment lookup")
            .expect("original must be rooted before cursor commit");
        assert_eq!(owner.substrate, khive_storage::AttachmentSubstrate::Note);
        assert_eq!(owner.content_ref.as_str(), content_ref);
        let fetched = registry
            .dispatch("blob.get", json!({"content_ref": content_ref}))
            .await
            .expect("quarantine original must be retrievable");
        let original = BASE64
            .decode(fetched["bytes"].as_str().expect("base64 original bytes"))
            .expect("valid base64 original bytes");
        assert_eq!(original, ORIGINAL_BYTES);
    }

    /// One page of pre-built envelopes, delivered once, from a channel that
    /// declares a quarantine retention limit.
    struct EmailBatchChannel {
        envelopes: Mutex<Vec<ChannelEnvelope>>,
        limit: Option<usize>,
    }

    #[async_trait]
    impl Channel for EmailBatchChannel {
        fn kind(&self) -> &'static str {
            "email"
        }

        fn quarantine_retention_limit(&self) -> Option<usize> {
            self.limit
        }

        async fn send(&self, _envelope: ChannelEnvelope) -> Result<(), ChannelError> {
            Ok(())
        }

        async fn poll(&self, _since: DateTime<Utc>) -> Result<Vec<ChannelEnvelope>, ChannelError> {
            panic!("the daemon poll loop must call poll_page, not poll");
        }

        async fn poll_page(
            &self,
            _since: DateTime<Utc>,
            _checkpoint: Option<&StoredChannelCheckpoint>,
        ) -> Result<ChannelPollPage, ChannelError> {
            let envelopes = std::mem::take(&mut *self.envelopes.lock().unwrap());
            let next_checkpoint = (!envelopes.is_empty()).then(|| ChannelCheckpoint {
                source: SOURCE.to_string(),
                generation: 11,
                high_water: Some(7),
            });
            Ok(ChannelPollPage {
                envelopes,
                next_checkpoint,
            })
        }
    }

    /// Published blob objects under `dir`: files named by a 64-hex digest.
    fn count_files(dir: &std::path::Path) -> usize {
        std::fs::read_dir(dir)
            .expect("read blob directory")
            .map(|entry| entry.expect("directory entry").path())
            .map(|path| {
                if path.is_dir() {
                    return count_files(&path);
                }
                let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
                usize::from(name.len() == 64 && name.bytes().all(|b| b.is_ascii_hexdigit()))
            })
            .sum()
    }

    /// Poll three distinct quarantined emails through the real poll loop
    /// under `limit`. Returns each stored note's properties in external-id
    /// order, plus the number of objects the blob store ended up holding.
    async fn poll_three_quarantined_emails(
        limit: Option<usize>,
    ) -> (Vec<serde_json::Value>, usize) {
        let envelopes = (1..=3)
            .map(|n| {
                let mut envelope = ChannelEnvelope::new(
                    "email:quarantine",
                    "email:maintainer@example.com",
                    format!("untrusted body {n}"),
                )
                .with_external_id(format!("imap:h:account:11:{n}"))
                .with_quarantine_replay(
                    format!("raw original number {n}").into_bytes(),
                    "email:maintainer@example.com",
                );
                envelope
                    .metadata
                    .insert("quarantined".to_string(), "true".to_string());
                envelope
                    .metadata
                    .insert("quarantine_reason".to_string(), "off-allowlist".to_string());
                envelope
            })
            .collect();
        let mut ch_registry = ChannelRegistry::new();
        ch_registry.register(Arc::new(EmailBatchChannel {
            envelopes: Mutex::new(envelopes),
            limit,
        }));

        let blob_dir = tempfile::tempdir().expect("blob tempdir");
        let blob_store = khive_db::stores::blob::FsBlobStore::new(blob_dir.path().to_path_buf(), 0)
            .expect("fs blob store");
        let runtime = KhiveRuntime::memory().expect("in-memory runtime");
        runtime
            .install_blob_store(Arc::new(blob_store))
            .expect("install blob store");
        let mut builder = VerbRegistryBuilder::new();
        builder.register(khive_pack_kg::KgPack::new(runtime.clone()));
        builder.register(
            khive_pack_comm::CommPack::new_with_channel_ingest_capability(
                runtime.clone(),
                khive_runtime::ChannelIngestCapability::grant_for_direct_composition(),
            ),
        );
        builder.register(khive_pack_blob::BlobPack::new(runtime.clone()));
        let registry = builder.build().expect("registry");

        let selected_keys = crate::serve::channel_registration::test_channel_keys(&ch_registry);
        let task = tokio::spawn(channel_poll_loop_registered(
            Arc::new(ch_registry),
            selected_keys,
            registry.clone(),
            "test-ns".to_string(),
            "actor:test".to_string(),
            tokio_util::sync::CancellationToken::new(),
        ));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        loop {
            let restored = load_channel_cursor(&registry, "email", "email")
                .await
                .expect("cursor_get must succeed");
            if restored
                .as_ref()
                .is_some_and(|stored| stored.checkpoint.high_water == Some(7))
            {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "every quarantined message must be recorded and the cursor must advance"
            );
            tokio::time::advance(std::time::Duration::from_millis(250)).await;
            for _ in 0..10 {
                tokio::task::yield_now().await;
            }
        }
        task.abort();

        let inbox = list_messages_as(&registry, "test-ns", Some("actor:test")).await;
        let mut properties: Vec<serde_json::Value> = inbox
            .iter()
            .map(|note| note["properties"].clone())
            .collect();
        properties.sort_by_key(|props| props["external_id"].as_str().map(str::to_string));
        (properties, count_files(blob_dir.path()))
    }

    #[tokio::test(start_paused = true)]
    async fn quarantine_originals_stop_at_the_retention_limit_but_every_record_is_kept() {
        let (notes, stored_objects) = poll_three_quarantined_emails(Some(2)).await;
        assert_eq!(notes.len(), 3, "every quarantined message is recorded");
        for retained in &notes[..2] {
            assert!(
                retained["quarantine_content_ref"].is_string(),
                "below the limit the original is retained: {retained}"
            );
            assert!(retained.get("quarantine_original_retained").is_none());
        }
        let omitted = &notes[2];
        assert_eq!(omitted["quarantined"], "true");
        assert_eq!(omitted["external_id"], "imap:h:account:11:3");
        assert!(
            omitted.get("quarantine_content_ref").is_none(),
            "past the limit no original is published: {omitted}"
        );
        assert_eq!(omitted["quarantine_original_retained"], "false");
        assert_eq!(
            omitted["quarantine_original_not_retained_reason"],
            "retention-limit"
        );
        assert_eq!(
            stored_objects, 2,
            "blob.put ran only for the two originals under the limit"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn quarantine_originals_are_all_retained_below_the_retention_limit() {
        let (notes, stored_objects) = poll_three_quarantined_emails(Some(10)).await;
        assert_eq!(notes.len(), 3);
        for retained in &notes {
            assert!(retained["quarantine_content_ref"].is_string());
            assert!(retained.get("quarantine_original_retained").is_none());
        }
        assert_eq!(stored_objects, 3);
    }

    #[tokio::test(start_paused = true)]
    async fn a_zero_retention_limit_stores_no_originals() {
        let (notes, stored_objects) = poll_three_quarantined_emails(Some(0)).await;
        assert_eq!(notes.len(), 3);
        for omitted in &notes {
            assert!(omitted.get("quarantine_content_ref").is_none());
            assert_eq!(omitted["quarantine_original_retained"], "false");
        }
        assert_eq!(stored_objects, 0);
    }

    /// Quarantine three messages that `comm.ingest` refused, through the
    /// ingest-failure path, under `limit`. Returns the stored message
    /// properties sorted by external id and the number of blob objects.
    async fn quarantine_three_refused_messages(
        limit: Option<usize>,
    ) -> (Vec<serde_json::Value>, usize) {
        let blob_dir = tempfile::tempdir().expect("blob tempdir");
        let blob_store = khive_db::stores::blob::FsBlobStore::new(blob_dir.path().to_path_buf(), 0)
            .expect("fs blob store");
        let runtime = KhiveRuntime::memory().expect("in-memory runtime");
        runtime
            .install_blob_store(Arc::new(blob_store))
            .expect("install blob store");
        let mut builder = VerbRegistryBuilder::new();
        builder.register(khive_pack_kg::KgPack::new(runtime.clone()));
        builder.register(
            khive_pack_comm::CommPack::new_with_channel_ingest_capability(
                runtime.clone(),
                khive_runtime::ChannelIngestCapability::grant_for_direct_composition(),
            ),
        );
        builder.register(khive_pack_blob::BlobPack::new(runtime.clone()));
        let registry = builder.build().expect("registry builds");

        for index in 1..=3u32 {
            let envelope = ChannelEnvelope::new(
                "email:maintainer@example.com",
                "email:mailbox@example.com",
                "refused body",
            )
            .with_external_id(format!("imap:h:refused:11:{index}"))
            .with_quarantine_replay(
                format!("original message {index}").into_bytes(),
                "email:maintainer@example.com",
            );
            quarantine_channel_ingest_failure(
                &registry,
                "test-ns",
                "email",
                "email",
                Some("actor:test"),
                &envelope,
                khive_runtime::ChannelIngestFailureClass::Permanent {
                    reason: "SecretDetected",
                },
                None,
                limit,
            )
            .await
            .expect("a refused message is always recorded");
        }

        let inbox = list_messages_as(&registry, "test-ns", Some("actor:test")).await;
        let mut properties: Vec<serde_json::Value> = inbox
            .iter()
            .map(|note| note["properties"].clone())
            .collect();
        properties.sort_by_key(|props| props["external_id"].as_str().map(str::to_string));
        (properties, count_files(blob_dir.path()))
    }

    #[tokio::test]
    async fn refused_message_originals_stop_at_the_retention_limit_but_every_record_is_kept() {
        let (notes, stored_objects) = quarantine_three_refused_messages(Some(2)).await;
        assert_eq!(notes.len(), 3, "every refused message is recorded");
        for retained in &notes[..2] {
            assert!(
                retained["quarantine_content_ref"].is_string(),
                "below the limit the original is retained: {retained}"
            );
            assert!(retained.get("quarantine_original_retained").is_none());
        }
        let omitted = &notes[2];
        assert_eq!(omitted["quarantined"], "true");
        assert_eq!(omitted["external_id"], "imap:h:refused:11:3");
        assert!(
            omitted.get("quarantine_content_ref").is_none(),
            "past the limit no original is published: {omitted}"
        );
        assert_eq!(omitted["quarantine_original_retained"], "false");
        assert_eq!(
            omitted["quarantine_original_not_retained_reason"],
            "retention-limit"
        );
        assert_eq!(
            stored_objects, 2,
            "blob.put ran only for the two originals under the limit"
        );
    }

    #[tokio::test]
    async fn refused_message_originals_are_unbounded_without_a_limit() {
        let (notes, stored_objects) = quarantine_three_refused_messages(None).await;
        assert_eq!(notes.len(), 3);
        for retained in &notes {
            assert!(retained["quarantine_content_ref"].is_string());
        }
        assert_eq!(stored_objects, 3);
    }

    #[tokio::test(start_paused = true)]
    async fn content_refusal_stores_exact_replay_and_ingests_body_free_quarantine() {
        const EXTERNAL_ID: &str = "imap:h:11:7";
        const REFUSED_BODY: &str = "AKIAFAKEKEY1234567890"; // gitleaks:allow
        const ORIGINAL_BYTES: &[u8] = b"From: maintainer@example.com\r\n\
                To: mailbox@example.com\r\n\
                Subject: replay fixture\r\n\
                \r\n\
                AKIAFAKEKEY1234567890"; // gitleaks:allow

        let envelope = ChannelEnvelope::new(
            "email:maintainer@example.com",
            "email:mailbox@example.com",
            REFUSED_BODY,
        )
        .with_external_id(EXTERNAL_ID)
        .with_quarantine_replay(ORIGINAL_BYTES.to_vec(), "email:maintainer@example.com");

        let mut ch_registry = ChannelRegistry::new();
        ch_registry.register(Arc::new(EmailOnceChannel {
            envelope: Mutex::new(Some(envelope)),
        }));

        let blob_dir = tempfile::tempdir().expect("blob tempdir");
        let blob_store = khive_db::stores::blob::FsBlobStore::new(blob_dir.path().to_path_buf(), 0)
            .expect("fs blob store");
        let runtime = KhiveRuntime::memory().expect("in-memory runtime");
        runtime
            .install_blob_store(Arc::new(blob_store))
            .expect("install blob store");
        let mut builder = VerbRegistryBuilder::new();
        builder.register(khive_pack_kg::KgPack::new(runtime.clone()));
        builder.register(
            khive_pack_comm::CommPack::new_with_channel_ingest_capability(
                runtime.clone(),
                khive_runtime::ChannelIngestCapability::grant_for_direct_composition(),
            ),
        );
        builder.register(khive_pack_blob::BlobPack::new(runtime.clone()));
        let registry = builder.build().expect("registry builds");
        ensure_channel_quarantine_storage(&registry)
            .await
            .expect("configured replay storage must pass channel startup preflight");

        let refused = registry
            .dispatch(
                "comm.ingest",
                json!({
                    "namespace": "test-ns",
                    "from": "email:maintainer@example.com",
                    "to": "email:mailbox@example.com",
                    "content": REFUSED_BODY,
                    "channel_kind": "email",
                    "external_id": EXTERNAL_ID,
                    "default_inbound_actor": "actor:test",
                }),
            )
            .await
            .expect_err("the fixture must exercise the real content gate");
        assert!(
            matches!(refused, khive_runtime::RuntimeError::SecretDetected(_)),
            "the replay test is invalid unless comm.ingest refuses the original content"
        );

        let selected_keys = crate::serve::channel_registration::test_channel_keys(&ch_registry);
        let task = tokio::spawn(channel_poll_loop_registered(
            Arc::new(ch_registry),
            selected_keys,
            registry.clone(),
            "test-ns".to_string(),
            "actor:test".to_string(),
            tokio_util::sync::CancellationToken::new(),
        ));

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        loop {
            let restored = load_channel_cursor(&registry, "email", "email")
                .await
                .expect("cursor_get must succeed");
            if restored
                .as_ref()
                .is_some_and(|stored| stored.checkpoint.high_water == Some(7))
            {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "a permanently refused message must quarantine and advance the cursor"
            );
            tokio::time::advance(std::time::Duration::from_millis(250)).await;
            for _ in 0..10 {
                tokio::task::yield_now().await;
            }
        }
        task.abort();

        let notes = list_messages_as(&registry, "test-ns", Some("actor:test")).await;
        assert_eq!(notes.len(), 1, "only the quarantine notification is stored");
        let quarantined = &notes[0];
        assert_eq!(
                quarantined["properties"]["from_actor"],
                "email:quarantine",
                "quarantine sender prefix invariant: `email:` keeps the notification visible to prefix-keyed consumers"
            );
        assert_eq!(quarantined["properties"]["external_id"], EXTERNAL_ID);
        assert_eq!(
            quarantined["properties"]["channel_slug"], "email",
            "the fixture adapter uses Channel::slug's default kind identity"
        );
        assert_eq!(
            quarantined["properties"]["quarantine_classification"],
            "permanent"
        );
        assert_eq!(
            quarantined["properties"]["quarantine_reason"],
            "SecretDetected"
        );
        assert!(
            !quarantined["content"]
                .as_str()
                .expect("note content")
                .contains(REFUSED_BODY),
            "the notification must never re-present the refused body"
        );

        let content_ref = quarantined["properties"]["quarantine_content_ref"]
            .as_str()
            .expect("quarantine ContentRef");
        let note_id = quarantined["id"]
            .as_str()
            .expect("quarantine note id")
            .parse::<uuid::Uuid>()
            .expect("quarantine note UUID");
        let owner = runtime
            .attachments()
            .expect("main attachment store")
            .get_attachment(note_id, "quarantine-original")
            .await
            .expect("attachment lookup")
            .expect("quarantined original must be rooted for blob GC");
        assert_eq!(owner.substrate, khive_storage::AttachmentSubstrate::Note);
        assert_eq!(owner.content_ref.as_str(), content_ref);
        let fetched = registry
            .dispatch("blob.get", json!({"content_ref": content_ref}))
            .await
            .expect("quarantine replay blob must be retrievable");
        let replay = BASE64
            .decode(fetched["bytes"].as_str().expect("base64 replay bytes"))
            .expect("valid base64 replay bytes");
        assert_eq!(
            replay, ORIGINAL_BYTES,
            "the replay ContentRef must round-trip the byte-exact original message"
        );

        // Simulate an older metadata-only quarantine, then retry the
        // stable transport id. Dedup must restore the owner row before
        // acknowledging the retry and advancing a channel cursor.
        runtime
            .attachments()
            .unwrap()
            .delete_attachment(note_id, "quarantine-original")
            .await
            .unwrap();
        let replay_envelope = ChannelEnvelope::new(
            "email:maintainer@example.com",
            "email:mailbox@example.com",
            REFUSED_BODY,
        )
        .with_external_id(EXTERNAL_ID)
        .with_quarantine_replay(ORIGINAL_BYTES.to_vec(), "email:maintainer@example.com");
        quarantine_channel_ingest_failure(
            &registry,
            "test-ns",
            "email",
            "email",
            Some("actor:test"),
            &replay_envelope,
            khive_runtime::ChannelIngestFailureClass::Permanent {
                reason: "SecretDetected",
            },
            None,
            None,
        )
        .await
        .expect("duplicate quarantine repairs its missing blob owner");
        let repaired = runtime
            .attachments()
            .unwrap()
            .get_attachment(note_id, "quarantine-original")
            .await
            .unwrap()
            .expect("retry restores the GC root");
        assert_eq!(repaired.content_ref.as_str(), content_ref);
    }

    #[tokio::test(start_paused = true)]
    async fn correlated_content_refusal_routes_quarantine_to_original_sender() {
        const EXTERNAL_ID: &str = "imap:correlated-quarantine:11:7";
        const REFUSED_BODY: &str = "AKIAFAKEKEY1234567890"; // gitleaks:allow

        let config = RuntimeConfig {
            db_path: None,
            actor_id: Some("lambda:original-sender".to_string()),
            ..RuntimeConfig::no_embeddings()
        };
        let runtime = KhiveRuntime::new(config).expect("in-memory sender runtime");
        let blob_dir = tempfile::tempdir().expect("blob tempdir");
        let blob_store = khive_db::stores::blob::FsBlobStore::new(blob_dir.path().to_path_buf(), 0)
            .expect("fs blob store");
        runtime
            .install_blob_store(Arc::new(blob_store))
            .expect("install blob store");
        let mut builder = VerbRegistryBuilder::new();
        builder.register(khive_pack_kg::KgPack::new(runtime.clone()));
        builder.register(
            khive_pack_comm::CommPack::new_with_channel_ingest_capability(
                runtime.clone(),
                khive_runtime::ChannelIngestCapability::grant_for_direct_composition(),
            ),
        );
        builder.register(khive_pack_blob::BlobPack::new(runtime.clone()));
        builder.with_actor_id(runtime.config().actor_id.clone());
        let registry = builder.build().expect("registry builds");
        ensure_channel_quarantine_storage(&registry)
            .await
            .expect("quarantine storage preflight");

        let sent = registry
            .dispatch(
                "comm.send",
                json!({"to": "email:recipient@example.com", "content": "original outbound"}),
            )
            .await
            .expect("original sender's outbound message");
        assert_eq!(sent["from"], "lambda:original-sender");
        let thread_id = sent["thread_id"]
            .as_str()
            .expect("outbound thread ID")
            .to_string();
        let envelope = ChannelEnvelope::new(
            "email:recipient@example.com",
            "email:mailbox@example.com",
            REFUSED_BODY,
        )
        .with_external_id(EXTERNAL_ID)
        .with_correlation(thread_id.clone())
        .with_quarantine_replay(
            REFUSED_BODY.as_bytes().to_vec(),
            "email:recipient@example.com",
        );

        let refused = registry
            .dispatch(
                "comm.ingest",
                json!({
                    "namespace": "local",
                    "from": envelope.from.clone(),
                    "to": envelope.to.clone(),
                    "content": envelope.content.clone(),
                    "channel_kind": "email",
                    "external_id": EXTERNAL_ID,
                    "correlation_external_id": thread_id.clone(),
                    "default_inbound_actor": "channel:email",
                }),
            )
            .await
            .expect_err("the real content gate must refuse the reply");
        assert!(matches!(
            refused,
            khive_runtime::RuntimeError::SecretDetected(_)
        ));

        let mut channels = ChannelRegistry::new();
        channels.register(Arc::new(EmailOnceChannel {
            envelope: Mutex::new(Some(envelope)),
        }));
        let selected_keys = crate::serve::channel_registration::test_channel_keys(&channels);
        let task = tokio::spawn(channel_poll_loop_registered(
            Arc::new(channels),
            selected_keys,
            registry.clone(),
            "local".to_string(),
            "channel:email".to_string(),
            tokio_util::sync::CancellationToken::new(),
        ));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        loop {
            let restored = load_channel_cursor(&registry, "email", "email")
                .await
                .expect("cursor lookup");
            if restored
                .as_ref()
                .is_some_and(|stored| stored.checkpoint.high_water == Some(7))
            {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "a refused correlated message must quarantine and advance the cursor"
            );
            tokio::time::advance(std::time::Duration::from_millis(250)).await;
            for _ in 0..10 {
                tokio::task::yield_now().await;
            }
        }
        task.abort();

        let listed = registry
            .dispatch(
                "list",
                json!({"namespace": "local", "kind": "message", "limit": 50}),
            )
            .await
            .expect("list messages");
        let quarantined: Vec<_> = listed["items"]
            .as_array()
            .expect("message items")
            .iter()
            .filter(|note| note["properties"]["external_id"] == EXTERNAL_ID)
            .collect();
        assert_eq!(quarantined.len(), 1, "one quarantine for the refused reply");
        let props = &quarantined[0]["properties"];
        assert_eq!(props["from_actor"], "email:quarantine");
        assert_eq!(props["to_actor"], "lambda:original-sender");
        assert_ne!(props["to_actor"], "channel:email");
        assert_eq!(props["thread_id"], sent["thread_id"]);
        assert_eq!(props["quarantine_reason"], "SecretDetected");
    }

    /// A real quarantine note plus GC-rooted original in one isolated
    /// runtime, shared by the retention deadline tests.
    async fn retained_quarantine_fixture() -> (
        tempfile::TempDir,
        KhiveRuntime,
        khive_runtime::VerbRegistry,
        uuid::Uuid,
        String,
    ) {
        let blob_dir = tempfile::tempdir().expect("blob tempdir");
        let blob_store = Arc::new(
            khive_db::stores::blob::FsBlobStore::new(blob_dir.path().to_path_buf(), 0)
                .expect("blob store"),
        );
        let runtime = KhiveRuntime::memory().expect("in-memory runtime");
        runtime
            .install_blob_store(blob_store.clone())
            .expect("install blob store");
        let mut builder = VerbRegistryBuilder::new();
        builder.register(khive_pack_kg::KgPack::new(runtime.clone()));
        builder.register(
            khive_pack_comm::CommPack::new_with_channel_ingest_capability(
                runtime.clone(),
                khive_runtime::ChannelIngestCapability::grant_for_direct_composition(),
            ),
        );
        builder.register(khive_pack_blob::BlobPack::new(runtime.clone()));
        let registry = builder.build().expect("registry");
        let original = b"retained quarantine original";
        let put = registry
            .dispatch("blob.put", json!({"bytes": BASE64.encode(original)}))
            .await
            .expect("publish original");
        let content_ref = put["content_ref"].as_str().unwrap().to_string();
        let ingested = registry
            .dispatch(
                "comm.ingest",
                json!({
                    "namespace": "retention-ns",
                    "from": "email:quarantine",
                    "to": "email:maintainer@example.com",
                    "content": "Inbound message quarantined",
                    "channel_kind": "email",
                    "channel_slug": "mailbox@example.com",
                    "external_id": "imap:retention:1:1",
                    "metadata": {
                        "quarantined": "true",
                        "quarantine_content_ref": content_ref,
                    }
                }),
            )
            .await
            .expect("ingest quarantine");
        let note_id = ingested["full_id"].as_str().unwrap().parse().unwrap();
        (blob_dir, runtime, registry, note_id, content_ref)
    }

    #[tokio::test]
    async fn expired_quarantine_removes_note_and_blob_attachment_reference() {
        let (_blob_dir, runtime, registry, note_id, content_ref) =
            retained_quarantine_fixture().await;
        let token = runtime
            .authorize(Namespace::parse("retention-ns").unwrap())
            .unwrap();
        let notes = runtime.notes(&token).unwrap();
        let annotator = runtime
            .create_note(
                &token,
                "observation",
                None,
                "quarantine cleanup edge fixture",
                None,
                None,
                vec![note_id],
            )
            .await
            .unwrap();
        let incident_edge_query = || SqlStatement {
            sql: "SELECT id FROM graph_edges \
                      WHERE source_id = ?1 AND target_id = ?2 AND relation = 'annotates'"
                .into(),
            params: vec![
                SqlValue::Text(annotator.id.to_string()),
                SqlValue::Text(note_id.to_string()),
            ],
            label: Some("quarantine_retention_incident_edges".into()),
        };
        let edges_before = runtime
            .sql()
            .reader()
            .await
            .unwrap()
            .query_all(incident_edge_query())
            .await
            .unwrap();
        assert_eq!(edges_before.len(), 1);
        let note = notes.get_note(note_id).await.unwrap().unwrap();
        let expires_at = note
            .expires_at
            .expect("quarantine note has a retention deadline");
        assert_eq!(
            expires_at,
            note.created_at + 14 * 24 * 60 * 60 * 1_000_000,
            "the default retention is fourteen days from note creation"
        );

        let before = registry
            .dispatch(
                "comm.cleanup_expired_quarantine",
                json!({
                    "namespace": "retention-ns",
                    "channel_kind": "email",
                    "channel_slug": "mailbox@example.com",
                    "as_of_micros": expires_at - 1,
                }),
            )
            .await
            .expect("pre-deadline cleanup");
        assert_eq!(before["deleted"], 0);
        assert!(notes.get_note(note_id).await.unwrap().is_some());
        assert!(runtime
            .attachments()
            .unwrap()
            .get_attachment(note_id, "quarantine-original")
            .await
            .unwrap()
            .is_some());

        let after = registry
            .dispatch(
                "comm.cleanup_expired_quarantine",
                json!({
                    "namespace": "retention-ns",
                    "channel_kind": "email",
                    "channel_slug": "mailbox@example.com",
                    "as_of_micros": expires_at,
                }),
            )
            .await
            .expect("expired cleanup");
        assert_eq!(after["deleted"], 1);
        assert!(notes.get_note(note_id).await.unwrap().is_none());
        let edges_after = runtime
            .sql()
            .reader()
            .await
            .unwrap()
            .query_all(incident_edge_query())
            .await
            .unwrap();
        assert!(edges_after.is_empty());
        assert!(runtime
            .attachments()
            .unwrap()
            .get_attachment(note_id, "quarantine-original")
            .await
            .unwrap()
            .is_none());

        let blob_attachment_refs = runtime
            .sql()
            .reader()
            .await
            .unwrap()
            .query_all(SqlStatement {
                sql: "SELECT record_uuid FROM attachments WHERE content_ref = ?1".into(),
                params: vec![SqlValue::Text(content_ref)],
                label: Some("quarantine_retention_attachment_refs".into()),
            })
            .await
            .unwrap();
        assert!(blob_attachment_refs.is_empty());
    }

    #[tokio::test]
    async fn legacy_slugless_cleanup_honors_retention_and_unowns_original() {
        let (_blob_dir, runtime, registry, old_id, content_ref) =
            retained_quarantine_fixture().await;
        let token = runtime
            .authorize(Namespace::parse("retention-ns").unwrap())
            .unwrap();
        let notes = runtime.notes(&token).unwrap();
        let attachments = runtime.attachments().unwrap();
        let other = registry
            .dispatch(
                "blob.put",
                json!({"bytes": BASE64.encode(b"other retained original")}),
            )
            .await
            .unwrap();
        let other_ref = other["content_ref"].as_str().unwrap().to_string();
        let ingest = |external_id: &str, slug: &str| {
            json!({
                "namespace": "retention-ns",
                "from": "email:quarantine",
                "to": "email:maintainer@example.com",
                "content": "Inbound message quarantined",
                "channel_kind": "email",
                "channel_slug": slug,
                "external_id": external_id,
                "metadata": {
                    "quarantined": "true",
                    "quarantine_content_ref": other_ref,
                }
            })
        };
        let young = registry
            .dispatch("comm.ingest", ingest("imap:retention:1:2", "young"))
            .await
            .unwrap();
        let young_id: uuid::Uuid = young["full_id"].as_str().unwrap().parse().unwrap();
        let slugged = registry
            .dispatch("comm.ingest", ingest("imap:retention:1:3", "named"))
            .await
            .unwrap();
        let slugged_id: uuid::Uuid = slugged["full_id"].as_str().unwrap().parse().unwrap();
        let as_of = Utc::now().timestamp_micros();
        let retention_us = 14 * 24 * 60 * 60 * 1_000_000;
        let sql = runtime.sql();
        let mut writer = sql.writer().await.unwrap();
        assert_eq!(
            writer
                .execute(SqlStatement {
                    sql:
                        "UPDATE notes SET properties = json_remove(properties, '$.channel_slug'), \
                              expires_at = NULL, created_at = ?1 WHERE id = ?2"
                            .into(),
                    params: vec![
                        SqlValue::Integer(as_of - retention_us - 1),
                        SqlValue::Text(old_id.to_string()),
                    ],
                    label: Some("old_slugless_retention_fixture".into()),
                })
                .await
                .unwrap(),
            1
        );
        assert_eq!(
                writer
                    .execute(SqlStatement {
                        sql: "UPDATE notes SET properties = json_set(properties, '$.channel_slug', '  '), \
                              expires_at = NULL, created_at = ?1 WHERE id = ?2"
                            .into(),
                        params: vec![
                            SqlValue::Integer(as_of - retention_us + 1),
                            SqlValue::Text(young_id.to_string()),
                        ],
                        label: Some("young_slugless_retention_fixture".into()),
                    })
                    .await
                    .unwrap(),
                1
            );
        assert_eq!(
            writer
                .execute(SqlStatement {
                    sql: "UPDATE notes SET expires_at = ?1 WHERE id = ?2".into(),
                    params: vec![
                        SqlValue::Integer(as_of - 1),
                        SqlValue::Text(slugged_id.to_string()),
                    ],
                    label: Some("due_slugged_retention_fixture".into()),
                })
                .await
                .unwrap(),
            1
        );
        drop(writer);

        let ordinary_blank = registry
            .dispatch(
                "comm.cleanup_expired_quarantine",
                json!({
                    "namespace": "retention-ns",
                    "channel_kind": "email",
                    "channel_slug": "",
                    "as_of_micros": as_of,
                }),
            )
            .await;
        assert!(matches!(
            ordinary_blank,
            Err(khive_runtime::RuntimeError::InvalidInput(_))
        ));

        let legacy_args = json!({
            "namespace": "retention-ns",
            "channel_kind": "email",
            "channel_slug": "",
            "mode": "legacy_slugless",
            "as_of_micros": as_of,
        });
        let first = registry
            .dispatch("comm.cleanup_expired_quarantine", legacy_args.clone())
            .await
            .unwrap();
        assert_eq!(first["deleted"], 1);
        assert!(notes.get_note(old_id).await.unwrap().is_none());
        assert!(
            attachments
                .get_attachment(old_id, "quarantine-original")
                .await
                .unwrap()
                .is_none(),
            "expired original must be unowned"
        );
        assert!(
            runtime
                .blob_store()
                .unwrap()
                .exists(&khive_storage::ContentRef::from_hex(content_ref.clone()).unwrap())
                .await
                .unwrap(),
            "retention cleanup leaves blob reclamation to the collector"
        );
        let original_owners = runtime
            .sql()
            .reader()
            .await
            .unwrap()
            .query_all(SqlStatement {
                sql: "SELECT record_uuid FROM attachments WHERE content_ref = ?1".into(),
                params: vec![SqlValue::Text(content_ref.clone())],
                label: Some("legacy_slugless_original_owners".into()),
            })
            .await
            .unwrap();
        assert!(
            original_owners.is_empty(),
            "expired original must have no owner rows"
        );
        for id in [young_id, slugged_id] {
            assert!(notes.get_note(id).await.unwrap().is_some());
            assert!(
                attachments
                    .get_attachment(id, "quarantine-original")
                    .await
                    .unwrap()
                    .is_some(),
                "nonselected originals stay rooted"
            );
        }
        let second = registry
            .dispatch("comm.cleanup_expired_quarantine", legacy_args)
            .await
            .unwrap();
        assert_eq!(second["deleted"], 0);
    }

    #[tokio::test]
    async fn channel_poll_cleanup_drains_legacy_slugless_partition() {
        let (_blob_dir, runtime, registry, note_id, _content_ref) =
            retained_quarantine_fixture().await;
        let old = Utc::now().timestamp_micros() - 14 * 24 * 60 * 60 * 1_000_000 - 1;
        assert_eq!(
            runtime
                .sql()
                .writer()
                .await
                .unwrap()
                .execute(SqlStatement {
                    sql:
                        "UPDATE notes SET properties = json_remove(properties, '$.channel_slug'), \
                              expires_at = NULL, created_at = ?1 WHERE id = ?2"
                            .into(),
                    params: vec![SqlValue::Integer(old), SqlValue::Text(note_id.to_string())],
                    label: Some("daemon_legacy_cleanup_fixture".into()),
                })
                .await
                .unwrap(),
            1
        );
        cleanup_expired_channel_quarantine(
            &registry,
            "retention-ns",
            "email",
            "mailbox@example.com",
        )
        .await
        .unwrap();
        let token = runtime
            .authorize(Namespace::parse("retention-ns").unwrap())
            .unwrap();
        assert!(runtime
            .notes(&token)
            .unwrap()
            .get_note(note_id)
            .await
            .unwrap()
            .is_none());
        assert!(runtime
            .attachments()
            .unwrap()
            .get_attachment(note_id, "quarantine-original")
            .await
            .unwrap()
            .is_none());
    }

    #[tokio::test]
    async fn channel_replay_leaves_slugless_legacy_quarantine_unclaimed() {
        let (_blob_dir, runtime, registry, note_id, content_ref) =
            retained_quarantine_fixture().await;
        let token = runtime
            .authorize(Namespace::parse("retention-ns").unwrap())
            .unwrap();
        let notes = runtime.notes(&token).unwrap();
        // Main's old shape had channel_kind and content_ref, but no
        // channel_slug, expires_at, or attachment owner.
        let sql = runtime.sql();
        let mut writer = sql.writer().await.unwrap();
        assert_eq!(
            writer
                .execute(SqlStatement {
                    sql:
                        "UPDATE notes SET properties = json_remove(properties, '$.channel_slug'), \
                              expires_at = NULL WHERE id = ?1"
                            .into(),
                    params: vec![SqlValue::Text(note_id.to_string())],
                    label: Some("main_shaped_quarantine_fixture".into()),
                })
                .await
                .unwrap(),
            1
        );
        drop(writer);
        let attachments = runtime.attachments().unwrap();
        assert!(attachments
            .delete_attachment(note_id, "quarantine-original")
            .await
            .unwrap());
        let legacy = notes.get_note(note_id).await.unwrap().unwrap();
        assert_eq!(legacy.properties.as_ref().unwrap()["channel_kind"], "email");
        assert!(legacy
            .properties
            .as_ref()
            .unwrap()
            .get("channel_slug")
            .is_none());
        assert_eq!(legacy.expires_at, None);

        let replay = |slug: &str| {
            json!({
                "namespace": "retention-ns",
                "from": "email:quarantine",
                "to": "email:maintainer@example.com",
                "content": "Inbound message quarantined",
                "channel_kind": "email",
                "channel_slug": slug,
                "external_id": "imap:retention:1:1",
                "metadata": {
                    "quarantined": "true",
                    "quarantine_content_ref": content_ref,
                }
            })
        };
        let mut wrong_kind = replay("mailbox@example.com");
        wrong_kind["channel_kind"] = json!("telegram");
        // ADR-056/V42 scopes the external ID by channel identity. This
        // retry may create its own quarantine, but must not repair or
        // acknowledge the legacy email row.
        let other_kind = registry
            .dispatch("comm.ingest", wrong_kind)
            .await
            .expect("another channel kind owns a separate dedup key");
        assert_eq!(other_kind["deduplicated"], false);
        let other_id: uuid::Uuid = other_kind["full_id"].as_str().unwrap().parse().unwrap();
        assert_ne!(other_id, note_id);
        let other = notes.get_note(other_id).await.unwrap().unwrap();
        assert_eq!(
            other.properties.as_ref().unwrap()["channel_kind"],
            "telegram"
        );
        let other_deadline = other.expires_at.expect("new quarantine has a deadline");
        assert_eq!(
            attachments
                .get_attachment(other_id, "quarantine-original")
                .await
                .unwrap()
                .unwrap()
                .content_ref
                .as_str(),
            content_ref
        );
        let legacy = notes.get_note(note_id).await.unwrap().unwrap();
        assert!(legacy
            .properties
            .as_ref()
            .unwrap()
            .get("channel_slug")
            .is_none());
        assert_eq!(legacy.expires_at, None);
        assert!(attachments
            .get_attachment(note_id, "quarantine-original")
            .await
            .unwrap()
            .is_none());
        let other_cleanup = registry
            .dispatch(
                "comm.cleanup_expired_quarantine",
                json!({
                    "namespace": "retention-ns",
                    "channel_kind": "telegram",
                    "channel_slug": "mailbox@example.com",
                    "as_of_micros": other_deadline,
                }),
            )
            .await
            .expect("other channel cleanup removes only its own quarantine");
        assert_eq!(other_cleanup["deleted"], 1);
        assert!(notes.get_note(other_id).await.unwrap().is_none());
        assert!(notes.get_note(note_id).await.unwrap().is_some());

        let replay_start = Utc::now().timestamp_micros();
        let acknowledged = registry
            .dispatch("comm.ingest", replay("mailbox@example.com"))
            .await
            .expect("channel-scoped replay creates its own quarantine");
        let replay_end = Utc::now().timestamp_micros();
        assert_eq!(acknowledged["deduplicated"], false);
        let scoped_id: uuid::Uuid = acknowledged["full_id"].as_str().unwrap().parse().unwrap();
        assert_ne!(scoped_id, note_id);
        let scoped = notes.get_note(scoped_id).await.unwrap().unwrap();
        assert_eq!(
            scoped.properties.as_ref().unwrap()["channel_slug"],
            "mailbox@example.com",
            "new quarantine must be selectable by the exact channel"
        );
        let expires_at = scoped
            .expires_at
            .expect("new quarantine must have a retention deadline");
        let grace_us = 14 * 24 * 60 * 60 * 1_000_000;
        assert!(
            (replay_start + grace_us..=replay_end + grace_us).contains(&expires_at),
            "deadline must derive from replay time and configured grace"
        );
        assert_eq!(
            attachments
                .get_attachment(scoped_id, "quarantine-original")
                .await
                .unwrap()
                .unwrap()
                .content_ref
                .as_str(),
            content_ref
        );
        let legacy = notes.get_note(note_id).await.unwrap().unwrap();
        assert!(legacy
            .properties
            .as_ref()
            .unwrap()
            .get("channel_slug")
            .is_none());
        assert_eq!(legacy.expires_at, None);
        assert!(attachments
            .get_attachment(note_id, "quarantine-original")
            .await
            .unwrap()
            .is_none());
        let mismatch = registry
            .dispatch("comm.ingest", replay("other@example.com"))
            .await
            .expect("a different slug owns a separate dedup key");
        assert_eq!(mismatch["deduplicated"], false);
        let mismatch_id: uuid::Uuid = mismatch["full_id"].as_str().unwrap().parse().unwrap();
        assert_ne!(mismatch_id, scoped_id);
        assert_ne!(mismatch_id, note_id);
        let mismatch_deadline = notes
            .get_note(mismatch_id)
            .await
            .unwrap()
            .unwrap()
            .expires_at
            .expect("other channel quarantine has a deadline");
        assert_eq!(
            notes.get_note(scoped_id).await.unwrap().unwrap().expires_at,
            Some(expires_at),
            "a different channel must not renew this deadline"
        );

        let deleted = registry
            .dispatch(
                "comm.cleanup_expired_quarantine",
                json!({
                    "namespace": "retention-ns",
                    "channel_kind": "email",
                    "channel_slug": "mailbox@example.com",
                    "as_of_micros": expires_at,
                }),
            )
            .await
            .expect("channel cleanup deletes only its scoped row");
        assert_eq!(deleted["deleted"], 1);
        assert!(notes.get_note(scoped_id).await.unwrap().is_none());
        assert!(notes.get_note(note_id).await.unwrap().is_some());
        assert!(notes.get_note(mismatch_id).await.unwrap().is_some());
        assert!(attachments
            .get_attachment(scoped_id, "quarantine-original")
            .await
            .unwrap()
            .is_none());
        let other_deleted = registry
            .dispatch(
                "comm.cleanup_expired_quarantine",
                json!({
                    "namespace": "retention-ns",
                    "channel_kind": "email",
                    "channel_slug": "other@example.com",
                    "as_of_micros": mismatch_deadline,
                }),
            )
            .await
            .expect("other channel cleanup deletes its scoped row");
        assert_eq!(other_deleted["deleted"], 1);
        assert!(notes.get_note(mismatch_id).await.unwrap().is_none());
        assert!(notes.get_note(note_id).await.unwrap().is_some());
        let mut reader = sql.reader().await.unwrap();
        let owners = reader
            .query_all(SqlStatement {
                sql: "SELECT record_uuid FROM attachments WHERE content_ref = ?1".into(),
                params: vec![SqlValue::Text(content_ref)],
                label: Some("main_shaped_quarantine_owner_refs".into()),
            })
            .await
            .unwrap();
        assert!(owners.is_empty(), "cleanup must unown the original blob");
    }

    #[tokio::test]
    async fn duplicate_quarantine_replay_preserves_later_deadline() {
        let (_blob_dir, runtime, registry, note_id, content_ref) =
            retained_quarantine_fixture().await;
        let token = runtime
            .authorize(Namespace::parse("retention-ns").unwrap())
            .unwrap();
        let notes = runtime.notes(&token).unwrap();
        let later = Utc::now().timestamp_micros() + 30 * 24 * 60 * 60 * 1_000_000;
        let sql = runtime.sql();
        let mut writer = sql.writer().await.unwrap();
        assert_eq!(
            writer
                .execute(SqlStatement {
                    sql: "UPDATE notes SET expires_at = ?1 WHERE id = ?2".into(),
                    params: vec![
                        SqlValue::Integer(later),
                        SqlValue::Text(note_id.to_string()),
                    ],
                    label: Some("later_quarantine_deadline_fixture".into()),
                })
                .await
                .unwrap(),
            1
        );
        drop(writer);
        let replayed = registry
            .dispatch(
                "comm.ingest",
                json!({
                    "namespace": "retention-ns",
                    "from": "email:quarantine",
                    "to": "email:maintainer@example.com",
                    "content": "Inbound message quarantined",
                    "channel_kind": "email",
                    "channel_slug": "mailbox@example.com",
                    "external_id": "imap:retention:1:1",
                    "metadata": {
                        "quarantined": "true",
                        "quarantine_content_ref": content_ref,
                    }
                }),
            )
            .await
            .expect("same-channel duplicate replay");
        assert_eq!(replayed["deduplicated"], true);
        assert_eq!(
            notes.get_note(note_id).await.unwrap().unwrap().expires_at,
            Some(later)
        );
    }

    #[tokio::test]
    async fn quarantine_original_is_readable_before_retention_deadline() {
        let (_blob_dir, runtime, registry, note_id, content_ref) =
            retained_quarantine_fixture().await;
        let token = runtime
            .authorize(Namespace::parse("retention-ns").unwrap())
            .unwrap();
        let note = runtime
            .notes(&token)
            .unwrap()
            .get_note(note_id)
            .await
            .unwrap()
            .unwrap();
        let expires_at = note.expires_at.expect("quarantine retention deadline");
        let cleanup = registry
            .dispatch(
                "comm.cleanup_expired_quarantine",
                json!({
                    "namespace": "retention-ns",
                    "channel_kind": "email",
                    "channel_slug": "mailbox@example.com",
                    "as_of_micros": expires_at - 1,
                }),
            )
            .await
            .expect("inside-retention cleanup");
        assert_eq!(cleanup["deleted"], 0);
        let fetched = registry
            .dispatch("blob.get", json!({"content_ref": content_ref}))
            .await
            .expect("original remains readable inside retention");
        assert_eq!(
            BASE64.decode(fetched["bytes"].as_str().unwrap()).unwrap(),
            b"retained quarantine original"
        );
    }

    /// Restart-across-a-checkpoint round-trip (issue #449 part b): once a
    /// page fully ingests and the cursor commits, a fresh call to
    /// `comm.cursor_get` (simulating a daemon restart reading the
    /// persisted row) must return the exact checkpoint that was
    /// committed -- proving the durable path round-trips independent of
    /// any in-process state.
    #[tokio::test]
    async fn committed_cursor_round_trips_across_a_fresh_cursor_get() {
        let runtime = KhiveRuntime::memory().expect("in-memory runtime");
        let mut builder = VerbRegistryBuilder::new();
        khive_runtime::PackRegistry::register_packs(
            &["kg".to_string(), "comm".to_string()],
            runtime.clone(),
            &mut builder,
        )
        .expect("register kg+comm through the factory path");
        let registry = builder.build().expect("registry builds");

        // Simulates a poll that crosses an IMAP UIDVALIDITY/date-window
        // boundary: commit once, then read it back as a brand-new
        // process (a new `comm.cursor_get` call, no shared in-memory
        // cursor) would on restart.
        commit_channel_cursor(
            &registry,
            "mock",
            "mailbox-a",
            &ChannelCheckpoint {
                source: SOURCE.to_string(),
                generation: 7,
                high_water: Some(123),
            },
        )
        .await
        .expect("cursor_commit must succeed");

        let restored = load_channel_cursor(&registry, "mock", "mailbox-a")
            .await
            .expect("cursor_get must succeed")
            .expect("a committed checkpoint must round-trip, not read back as absent");

        assert_eq!(restored.checkpoint.source, SOURCE);
        assert_eq!(restored.checkpoint.generation, 7);
        assert_eq!(restored.checkpoint.high_water, Some(123));
    }
}

/// Regression tests for issue #449: a channel's
/// bootstrap `since` floor (the date used in the IMAP `SINCE` clause
/// while no UID high-water is committed yet) must only advance once
/// `cursor_get`, `poll_page`, every `comm.ingest`, and `cursor_commit`
/// have all succeeded for that channel's cycle. A cursor_get failure or
/// an ingest failure that blocks the first commit must leave the floor
/// exactly where it was, so a later successful cycle still searches from
/// the original floor rather than a newer date -- otherwise, if the
/// failing cycles spanned a calendar-day boundary, mail from the earlier
/// day would be permanently skipped.
#[cfg(feature = "channel-email")]
mod bootstrap_since_floor_tests {
    use super::*;
    use async_trait::async_trait;
    use chrono::{DateTime, Utc};
    use khive_channel::{
        Channel, ChannelEnvelope, ChannelError, ChannelPollPage, ChannelRegistry,
        StoredChannelCheckpoint,
    };
    use khive_runtime::{KhiveRuntime, VerbRegistryBuilder};
    use khive_storage::types::{SqlStatement, SqlValue};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    /// A channel that just records the `since` it is called with on
    /// every `poll_page` call and always reports a clean, empty page --
    /// harmless to call repeatedly, so the test can drive many ticks and
    /// inspect only the recorded `since` history.
    struct RecordingChannel {
        kind: &'static str,
        since_calls: Arc<Mutex<Vec<DateTime<Utc>>>>,
    }

    #[async_trait]
    impl Channel for RecordingChannel {
        fn kind(&self) -> &'static str {
            self.kind
        }

        async fn send(&self, _envelope: ChannelEnvelope) -> Result<(), ChannelError> {
            Ok(())
        }

        async fn poll(&self, _since: DateTime<Utc>) -> Result<Vec<ChannelEnvelope>, ChannelError> {
            panic!("the daemon poll loop must call poll_page, not poll");
        }

        async fn poll_page(
            &self,
            since: DateTime<Utc>,
            _checkpoint: Option<&StoredChannelCheckpoint>,
        ) -> Result<ChannelPollPage, ChannelError> {
            self.since_calls.lock().unwrap().push(since);
            Ok(ChannelPollPage {
                envelopes: vec![],
                next_checkpoint: None,
            })
        }
    }

    /// A channel whose first `poll_page` call returns one envelope that
    /// permanently fails `comm.ingest` validation (empty `content`),
    /// blocking that cycle's first-ever commit; every later call returns
    /// no envelopes so the cycle cleanly completes. Also records `since`
    /// on every call.
    struct IngestFailsOnceChannel {
        call_count: AtomicUsize,
        since_calls: Arc<Mutex<Vec<DateTime<Utc>>>>,
    }

    #[async_trait]
    impl Channel for IngestFailsOnceChannel {
        fn kind(&self) -> &'static str {
            "mock_ingest_fails_once"
        }

        async fn send(&self, _envelope: ChannelEnvelope) -> Result<(), ChannelError> {
            Ok(())
        }

        async fn poll(&self, _since: DateTime<Utc>) -> Result<Vec<ChannelEnvelope>, ChannelError> {
            panic!("the daemon poll loop must call poll_page, not poll");
        }

        async fn poll_page(
            &self,
            since: DateTime<Utc>,
            _checkpoint: Option<&StoredChannelCheckpoint>,
        ) -> Result<ChannelPollPage, ChannelError> {
            self.since_calls.lock().unwrap().push(since);
            if self.call_count.fetch_add(1, Ordering::SeqCst) == 0 {
                let bad =
                    ChannelEnvelope::new("email:sender@example.com", "email:me@example.com", "");
                Ok(ChannelPollPage {
                    envelopes: vec![bad],
                    next_checkpoint: None,
                })
            } else {
                Ok(ChannelPollPage {
                    envelopes: vec![],
                    next_checkpoint: None,
                })
            }
        }
    }

    /// Drive the paused virtual clock forward in small steps, yielding
    /// after each one, until `calls` has recorded at least `target`
    /// entries (mirrors `cursor_commit_gating_tests`' convergence
    /// pattern: the loop's `comm.*` dispatches need several cooperative
    /// sleep/wake round-trips under a paused clock to settle, so a
    /// single large `advance` can outrun a timer the task has not
    /// re-armed yet).
    async fn advance_until_calls(calls: &Mutex<Vec<DateTime<Utc>>>, target: usize) {
        for _ in 0..2000 {
            if calls.lock().unwrap().len() >= target {
                return;
            }
            tokio::time::advance(std::time::Duration::from_millis(250)).await;
            for _ in 0..10 {
                tokio::task::yield_now().await;
            }
        }
    }

    /// Cross-date regression (issue #449 High, failure shape 1): a
    /// `comm.cursor_get` failure on a channel's first cycle must not
    /// lose that channel's bootstrap floor. This corrupts the durable
    /// cursor row for `mock_broken_cursor_get` directly (an unparseable
    /// `generation` column) so its very first `cursor_get` fails and the
    /// channel is skipped for that tick, then repairs the row before the
    /// next tick. A `mock_control` channel with no corruption is polled
    /// on every tick as a same-run reference for what the *first* tick's
    /// floor actually was -- if the fix works, the broken channel's
    /// first successful `poll_page` call (after recovery) sees the exact
    /// same `since` as the control channel's very first call, proving
    /// the floor survived the cursor_get failure instead of jumping
    /// forward to a later tick's timestamp (which, across a calendar-day
    /// boundary, would silently drop the previous day's mail from the
    /// IMAP `SINCE` search).
    #[tokio::test(start_paused = true)]
    async fn cursor_get_failure_preserves_the_bootstrap_floor() {
        const BROKEN_KIND: &str = "mock_broken_cursor_get";

        let runtime = KhiveRuntime::memory().expect("in-memory runtime");
        let mut builder = VerbRegistryBuilder::new();
        khive_runtime::PackRegistry::register_packs(
            &["kg".to_string(), "comm".to_string()],
            runtime.clone(),
            &mut builder,
        )
        .expect("register kg+comm through the factory path");
        let registry = builder.build().expect("registry builds");

        // Seed a valid row (also bootstraps the pack-owned schema), then
        // corrupt `generation` in place so cursor_get's column-type match
        // falls through to its "malformed" error arm.
        commit_channel_cursor(
            &registry,
            BROKEN_KIND,
            BROKEN_KIND,
            &khive_channel::ChannelCheckpoint {
                source: "seed".to_string(),
                generation: 1,
                high_water: Some(1),
            },
        )
        .await
        .expect("seed cursor_commit must succeed");

        let sql = runtime.sql();
        {
            let mut w = sql.writer().await.expect("writer");
            w.execute(SqlStatement {
                sql: "UPDATE comm_channel_cursor SET generation = 1.5 \
                          WHERE channel_kind = ?1 AND channel_slug = ?2"
                    .into(),
                params: vec![
                    SqlValue::Text(BROKEN_KIND.to_string()),
                    SqlValue::Text(BROKEN_KIND.to_string()),
                ],
                label: Some("test_corrupt_generation".into()),
            })
            .await
            .expect("corrupting update must succeed");
        }

        let control_calls = Arc::new(Mutex::new(Vec::new()));
        let broken_calls = Arc::new(Mutex::new(Vec::new()));

        let mut ch_registry = ChannelRegistry::new();
        ch_registry.register(Arc::new(RecordingChannel {
            kind: "mock_control",
            since_calls: control_calls.clone(),
        }));
        ch_registry.register(Arc::new(RecordingChannel {
            kind: BROKEN_KIND,
            since_calls: broken_calls.clone(),
        }));

        let selected_keys = crate::serve::channel_registration::test_channel_keys(&ch_registry);
        let task = tokio::spawn(channel_poll_loop_registered(
            Arc::new(ch_registry),
            selected_keys,
            registry.clone(),
            "test-ns".to_string(),
            "actor:test".to_string(),
            tokio_util::sync::CancellationToken::new(),
        ));

        // Tick 1: control succeeds (records the tick's floor); the
        // broken channel's cursor_get fails on the corrupted row, so it
        // is skipped and records nothing.
        advance_until_calls(&control_calls, 1).await;
        assert_eq!(
            control_calls.lock().unwrap().len(),
            1,
            "control channel must be polled on the first tick"
        );
        assert_eq!(
            broken_calls.lock().unwrap().len(),
            0,
            "the broken channel must be skipped while cursor_get fails"
        );

        // Repair the row so cursor_get succeeds from the next tick on.
        {
            let mut w = sql.writer().await.expect("writer");
            w.execute(SqlStatement {
                sql: "UPDATE comm_channel_cursor SET generation = 1 \
                          WHERE channel_kind = ?1 AND channel_slug = ?2"
                    .into(),
                params: vec![
                    SqlValue::Text(BROKEN_KIND.to_string()),
                    SqlValue::Text(BROKEN_KIND.to_string()),
                ],
                label: Some("test_repair_generation".into()),
            })
            .await
            .expect("repairing update must succeed");
        }

        // Tick 2: cursor_get now succeeds and the broken channel is
        // finally polled for the first time.
        advance_until_calls(&broken_calls, 1).await;
        task.abort();

        let control_first = control_calls.lock().unwrap()[0];
        let broken_first = *broken_calls
            .lock()
            .unwrap()
            .first()
            .expect("the broken channel must have been polled after recovery");

        assert_eq!(
            broken_first, control_first,
            "the broken channel's first poll_page call must see the SAME \
                 bootstrap floor as the control channel's very first call \
                 ({control_first:?}), not a later tick's timestamp \
                 ({broken_first:?}) -- the cursor_get failure must not have \
                 lost the earlier floor"
        );
    }

    /// Cross-date regression (issue #449 High, failure shape 2): an
    /// ingest failure that blocks a channel's first-ever `cursor_commit`
    /// must not lose that channel's bootstrap floor either. Uses the
    /// same same-run control-channel comparison as the cursor_get test
    /// above.
    #[tokio::test(start_paused = true)]
    async fn quarantine_ingest_failure_blocking_first_commit_preserves_the_bootstrap_floor() {
        let runtime = KhiveRuntime::memory().expect("in-memory runtime");
        let mut builder = VerbRegistryBuilder::new();
        khive_runtime::PackRegistry::register_packs(
            &["kg".to_string(), "comm".to_string()],
            runtime.clone(),
            &mut builder,
        )
        .expect("register kg+comm through the factory path");
        let registry = builder.build().expect("registry builds");

        let control_calls = Arc::new(Mutex::new(Vec::new()));
        let failing_calls = Arc::new(Mutex::new(Vec::new()));

        let mut ch_registry = ChannelRegistry::new();
        ch_registry.register(Arc::new(RecordingChannel {
            kind: "mock_control",
            since_calls: control_calls.clone(),
        }));
        ch_registry.register(Arc::new(IngestFailsOnceChannel {
            call_count: AtomicUsize::new(0),
            since_calls: failing_calls.clone(),
        }));

        let selected_keys = crate::serve::channel_registration::test_channel_keys(&ch_registry);
        let task = tokio::spawn(channel_poll_loop_registered(
            Arc::new(ch_registry),
            selected_keys,
            registry.clone(),
            "test-ns".to_string(),
            "actor:test".to_string(),
            tokio_util::sync::CancellationToken::new(),
        ));

        // Tick 1: control succeeds; the ingest-failing channel is polled
        // (records `since`) but its one envelope fails comm.ingest, so
        // no checkpoint is committed for it this tick.
        advance_until_calls(&control_calls, 1).await;
        advance_until_calls(&failing_calls, 1).await;
        assert_eq!(control_calls.lock().unwrap().len(), 1);
        assert_eq!(
            failing_calls.lock().unwrap().len(),
            1,
            "poll_page is still called even though ingest will fail"
        );

        // Tick 2: the channel is polled again (its envelope now ingests
        // cleanly with no bad message), and its cycle finally succeeds.
        advance_until_calls(&failing_calls, 2).await;
        task.abort();

        let control_first = control_calls.lock().unwrap()[0];
        let failing_calls = failing_calls.lock().unwrap();
        assert_eq!(
            failing_calls.len(),
            2,
            "the channel must have been polled again on the second tick"
        );

        assert_eq!(
            failing_calls[0], control_first,
            "the first poll_page call's `since` must match the control \
                 channel's first-tick floor"
        );
        assert_eq!(
            failing_calls[1], control_first,
            "the SECOND poll_page call's `since` must still match the \
                 same original floor ({control_first:?}), not a fresh \
                 timestamp from the tick where the ingest failure blocked \
                 the first commit ({:?}) -- otherwise a failure spanning a \
                 calendar-day boundary would permanently skip the earlier \
                 day's uncommitted mail",
            failing_calls[1]
        );
    }

    /// First-tick regression (issue #449): the
    /// very first bootstrap floor a channel ever sees must be seeded
    /// from when the daemon started, not from whenever the loop's
    /// first sleep happens to finish. Runs on a live (unpaused) clock
    /// on purpose -- `tokio::time::pause` only fast-forwards the
    /// virtual timer, not `Utc::now()`, so it cannot observe a
    /// regression where `since` is captured after the sleep instead of
    /// before the loop is entered. If the loop ever goes back to
    /// computing that floor post-sleep, a daemon started just before
    /// UTC midnight whose first tick lands just after it would seed
    /// the new day and permanently skip the previous day's mail.
    #[tokio::test]
    async fn first_tick_uses_startup_time_not_post_sleep_time() {
        let runtime = KhiveRuntime::memory().expect("in-memory runtime");
        let mut builder = VerbRegistryBuilder::new();
        khive_runtime::PackRegistry::register_packs(
            &["kg".to_string(), "comm".to_string()],
            runtime.clone(),
            &mut builder,
        )
        .expect("register kg+comm through the factory path");
        let registry = builder.build().expect("registry builds");

        let calls = Arc::new(Mutex::new(Vec::new()));
        let mut ch_registry = ChannelRegistry::new();
        ch_registry.register(Arc::new(RecordingChannel {
            kind: "mock_startup_clock",
            since_calls: calls.clone(),
        }));

        let startup = Utc::now();
        let selected_keys = crate::serve::channel_registration::test_channel_keys(&ch_registry);
        let task = tokio::spawn(channel_poll_loop_registered(
            Arc::new(ch_registry),
            selected_keys,
            registry.clone(),
            "test-ns".to_string(),
            "actor:test".to_string(),
            tokio_util::sync::CancellationToken::new(),
        ));

        // Real-time wait for the loop's first (~5s) tick to fire.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
        loop {
            if !calls.lock().unwrap().is_empty() {
                break;
            }
            assert!(
                std::time::Instant::now() <= deadline,
                "first poll_page call did not arrive within 15s"
            );
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        task.abort();

        let first_since = calls.lock().unwrap()[0];
        let drift_ms = (first_since - startup).num_milliseconds().abs();
        assert!(
            drift_ms < 2_000,
            "the first poll_page call's `since` ({first_since:?}) must \
                 reflect the daemon's startup time ({startup:?}), not a \
                 timestamp captured after the loop's first ~5s sleep -- a \
                 {drift_ms}ms drift means the floor is still seeded \
                 post-sleep, which would drop a full day of mail if that \
                 sleep happened to cross a calendar-day boundary"
        );
    }
}

/// The sweep-lifecycle guard funnels every serve-path early return
/// through the unconditional sweep shutdown: transport-resolution
/// failure must still complete promptly (the sweep task is shut down
/// and awaited, not leaked past the error return).
#[tokio::test]
#[serial]
#[serial_test::serial(config_ledger)]
async fn serve_with_session_sweep_completes_shutdown_on_unknown_transport() {
    use clap::Parser;

    let dir = tempfile::tempdir().expect("temp dir");
    let db_path = dir.path().join("khive.db");
    let config_path = write_config(dir.path(), "");
    let args = Args::parse_from([
        "kkernel",
        "--db",
        db_path.to_str().expect("utf8 path"),
        "--config",
        config_path.to_str().expect("utf8 path"),
        "--transport",
        "no-such-transport",
        "--no-embed",
        "--pack",
        "kg",
    ]);
    let (server, _schedule_rt) = build_server(&args).await.expect("build server");

    let registry = TransportRegistry::default();
    let err = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        serve_with_session_sweep(server, &args, &registry),
    )
    .await
    .expect("guard must complete promptly, including sweep shutdown")
    .expect_err("unknown transport must fail resolution");
    assert!(
        err.to_string().contains("unknown transport"),
        "unexpected error: {err}"
    );

    // No heartbeat entry may survive the guard's explicit shutdown —
    // the sweep never went over-threshold here, and its clean-shutdown
    // path removes any heartbeat it did write.
    let heartbeat = dir
        .path()
        .join("khive.db.walpin")
        .join(format!("{}.json", std::process::id()));
    assert!(
        !heartbeat.exists(),
        "sweep heartbeat must not survive the serve guard"
    );
}

/// Discriminating regression for the sweep-lifecycle guard: the old
/// code's early `?` return on transport resolution dropped the handle
/// without awaiting shutdown, so the task's exit raced the caller's
/// resume. The guard must await `SessionSweepHandle::shutdown` on the
/// error path — observed here via an injected task whose completion
/// flag flips only after it receives the shutdown signal, checked
/// synchronously the moment the guard returns.
#[tokio::test]
#[serial]
#[serial_test::serial(config_ledger)]
async fn serve_guard_awaits_sweep_shutdown_before_returning() {
    use clap::Parser;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    let dir = tempfile::tempdir().expect("temp dir");
    let db_path = dir.path().join("khive.db");
    let config_path = write_config(dir.path(), "");
    let args = Args::parse_from([
        "kkernel",
        "--db",
        db_path.to_str().expect("utf8 path"),
        "--config",
        config_path.to_str().expect("utf8 path"),
        "--transport",
        "no-such-transport",
        "--no-embed",
        "--pack",
        "kg",
    ]);
    let (server, _schedule_rt) = build_server(&args).await.expect("build server");

    let completed = Arc::new(AtomicBool::new(false));
    let (shutdown_tx, mut shutdown_rx) = tokio::sync::watch::channel(());
    let join = tokio::spawn({
        let completed = Arc::clone(&completed);
        async move {
            let _ = shutdown_rx.changed().await;
            completed.store(true, Ordering::SeqCst);
        }
    });
    let handle = SessionSweepHandle { shutdown_tx, join };

    let registry = TransportRegistry::default();
    let err = serve_holding_sweep(Some(handle), server, &args, &registry)
        .await
        .expect_err("unknown transport must fail resolution");
    assert!(
        err.to_string().contains("unknown transport"),
        "unexpected error: {err}"
    );
    assert!(
        completed.load(Ordering::SeqCst),
        "the guard must await sweep shutdown before returning on the \
             transport-resolution error path — an unawaited (dropped) handle \
             leaves this flag unset at the moment the guard returns"
    );
}

#[cfg(any(feature = "channel-email", feature = "channel-telegram"))]
#[tokio::test]
async fn channel_cycle_wait_reports_shutdown_instead_of_finishing_its_interval() {
    let token = tokio_util::sync::CancellationToken::new();
    let canceller = token.clone();
    tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        canceller.cancel();
    });
    // The interval outlasts the cancellation by minutes, so a wait that
    // does not read the token cannot return inside this bound: the arm
    // fails on the timeout rather than hanging the suite.
    let ran_a_full_interval = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        channel_cycle_wait(std::time::Duration::from_secs(300), &token),
    )
    .await
    .expect("shutdown must end the wait, well inside the daemon's drain window");
    assert!(
        !ran_a_full_interval,
        "a cancelled token must report shutdown so the loop stops, not a completed interval"
    );
}

#[cfg(any(feature = "channel-email", feature = "channel-telegram"))]
#[tokio::test]
async fn channel_cycle_wait_completes_its_interval_while_the_daemon_runs() {
    let token = tokio_util::sync::CancellationToken::new();
    assert!(
        channel_cycle_wait(std::time::Duration::from_millis(10), &token).await,
        "an uncancelled wait must complete its interval and keep the loop polling"
    );
}

#[cfg(feature = "channel-email")]
#[tokio::test]
async fn channel_poll_loop_leaves_on_its_own_token_not_a_process_global() {
    // The loop is handed a token nobody else holds, so this asserts the
    // parameter is the one it reads: with the pre-fix body (which read
    // `khive_runtime::daemon_shutdown_token()`) cancelling this token
    // does nothing and the join below times out.
    let runtime = khive_runtime::KhiveRuntime::memory().expect("in-memory runtime");
    let mut builder = khive_runtime::VerbRegistryBuilder::new();
    khive_runtime::PackRegistry::register_packs(
        &["kg".to_string(), "comm".to_string()],
        runtime.clone(),
        &mut builder,
    )
    .expect("register kg+comm through the factory path");
    let registry = builder.build().expect("registry builds");
    let token = tokio_util::sync::CancellationToken::new();
    let task = tokio::spawn(channel_poll_loop_registered(
        std::sync::Arc::new(khive_channel::ChannelRegistry::new()),
        Vec::new(),
        registry,
        "test-ns".to_string(),
        "actor:test".to_string(),
        token.clone(),
    ));
    token.cancel();
    tokio::time::timeout(std::time::Duration::from_secs(10), task)
        .await
        .expect("the loop must observe the token it was handed and return")
        .expect("the loop task must not panic");
}

const ISSUE2768_LEGACY_GRANTS: &str = "CREATE TABLE tool_grants (
        id TEXT PRIMARY KEY, namespace TEXT NOT NULL, actor TEXT NOT NULL,
        tool TEXT NOT NULL, scope TEXT, reason TEXT, status TEXT NOT NULL,
        requested_at INTEGER NOT NULL, decided_at INTEGER, decided_by TEXT,
        expires_at INTEGER, decision_note TEXT)";

const ISSUE2768_LEGACY_POLICY: &str = "CREATE TABLE tool_policy (
        id TEXT PRIMARY KEY, namespace TEXT NOT NULL, actor TEXT NOT NULL,
        tool TEXT NOT NULL, decision TEXT NOT NULL, note TEXT,
        created_at INTEGER NOT NULL, created_by TEXT)";

type Issue2768TableShape = Vec<(String, String, i64, Option<String>, i64, i64)>;

fn issue2768_runtime_config() -> RuntimeConfig {
    RuntimeConfig {
        db_path: None,
        embedding_model: None,
        additional_embedding_models: vec![],
        packs: vec!["kg".into(), "tool".into()],
        actor_id: Some("issue2768-test".into()),
        ..RuntimeConfig::default()
    }
}

fn issue2768_tool_shape(
    backend: &StorageBackend,
) -> std::collections::BTreeMap<String, Issue2768TableShape> {
    let reader = backend.pool().reader().unwrap();
    let tables: std::collections::BTreeSet<_> =
        khive_pack_tool::vocab::TOOL_SCHEMA_COLUMN_ADDITIONS
            .iter()
            .map(|column| column.table)
            .collect();
    let mut shape = std::collections::BTreeMap::new();
    for table in tables {
        let rows: String = reader
                .query_row(
                    "SELECT json_group_array(json_array(name, type, \"notnull\", dflt_value, pk, hidden)) FROM (SELECT name, type, \"notnull\", dflt_value, pk, hidden FROM pragma_table_xinfo(?1, 'main') ORDER BY cid)",
                    [table],
                    |row| row.get(0),
                )
                .unwrap();
        let columns: Issue2768TableShape = serde_json::from_str(&rows).unwrap();
        if !columns.is_empty() {
            shape.insert(table.to_string(), columns);
        }
    }
    shape
}

fn issue2768_seed_tool_database(path: &std::path::Path, upgraded: bool) {
    let backend = StorageBackend::sqlite_for_test(path).unwrap();
    backend.prepare_core_schema().unwrap();
    backend
        .apply_pack_ddl_statements(&[ISSUE2768_LEGACY_GRANTS, ISSUE2768_LEGACY_POLICY])
        .unwrap();
    if upgraded {
        backend
            .apply_pack_ddl_statements_with_columns(
                &khive_pack_tool::vocab::TOOL_SCHEMA_PLAN_STMTS,
                &khive_pack_tool::vocab::TOOL_SCHEMA_COLUMN_ADDITIONS,
            )
            .unwrap();
    }
}

fn issue2768_multi_config(
    main_path: &std::path::Path,
    tool_path: &std::path::Path,
    tool_read_only: bool,
) -> KhiveConfig {
    KhiveConfig {
        backends: vec![
            BackendConfig {
                name: "main".into(),
                kind: BackendKind::Sqlite,
                path: Some(main_path.to_path_buf()),
                cache_mb: None,
                journal_mode: None,
                wal_ceiling_bytes: None,
                disk_reserve_bytes: None,
                disk_guard_deadline_ms: None,
                served_kinds: None,
                read_only: false,
            },
            BackendConfig {
                name: "tool-store".into(),
                kind: BackendKind::Sqlite,
                path: Some(tool_path.to_path_buf()),
                cache_mb: None,
                journal_mode: None,
                wal_ceiling_bytes: None,
                disk_reserve_bytes: None,
                disk_guard_deadline_ms: None,
                served_kinds: None,
                read_only: tool_read_only,
            },
        ],
        packs: HashMap::from([(
            "tool".into(),
            khive_runtime::PackConfig {
                backend: "tool-store".into(),
                verbs_disabled: Vec::new(),
                no_embed: true,
            },
        )]),
        ..KhiveConfig::default()
    }
}

#[test]
#[serial_test::serial(config_ledger)]
fn issue2768_single_backend_refuses_failed_pack_plan_and_rolls_back() {
    let runtime = KhiveRuntime::new(issue2768_runtime_config()).unwrap();
    runtime
        .backend()
        .apply_pack_ddl_statements(&["CREATE TABLE tool_grants (id TEXT PRIMARY KEY)"])
        .unwrap();
    let before = issue2768_tool_shape(runtime.backend());
    let error = match KhiveMcpServer::new(runtime) {
        Ok(_) => panic!("must not expose grant verbs after their schema plan fails"),
        Err(error) => error,
    };
    let message = error.to_string();
    assert!(message.contains("pack schema boot failure"), "{message}");
    assert!(message.contains("tool"), "{message}");
    assert!(
        message.contains("namespace"),
        "fixture must fail after adding the pin columns: {message}"
    );
    assert!(matches!(
        &error.failure,
        crate::server::PackRegFailure::Schema(_)
    ));
    assert_eq!(issue2768_tool_shape(error.runtime.backend()), before);
    let reader = error.runtime.backend().pool().reader().unwrap();
    let policies: i64 = reader
        .query_row(
            "SELECT count(*) FROM sqlite_schema WHERE type='table' AND name='tool_policy'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(
        policies, 0,
        "the failed tool plan also rolls back its earlier CREATE"
    );
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn issue2768_successful_single_and_multi_boot_have_the_same_upgraded_shape() {
    let fresh = KhiveRuntime::new(issue2768_runtime_config()).unwrap();
    let fresh_observer = fresh.clone();
    let _fresh_server = KhiveMcpServer::new(fresh).unwrap();
    let expected = issue2768_tool_shape(fresh_observer.backend());

    let single = KhiveRuntime::new(issue2768_runtime_config()).unwrap();
    single
        .backend()
        .apply_pack_ddl_statements(&[ISSUE2768_LEGACY_GRANTS, ISSUE2768_LEGACY_POLICY])
        .unwrap();
    let single_observer = single.clone();
    let before = issue2768_tool_shape(single_observer.backend());
    assert_eq!(
        expected.keys().collect::<Vec<_>>(),
        before.keys().collect::<Vec<_>>()
    );
    for (table, legacy_columns) in &before {
        let current_columns = &expected[table];
        let additions: Vec<_> = khive_pack_tool::vocab::TOOL_SCHEMA_COLUMN_ADDITIONS
            .iter()
            .filter(|column| column.table == table.as_str())
            .collect();
        assert_eq!(
            current_columns.len(),
            legacy_columns.len() + additions.len(),
            "{table}"
        );
        assert_eq!(
            &current_columns[..legacy_columns.len()],
            legacy_columns.as_slice(),
            "{table}"
        );
        for addition in additions {
            assert!(
                current_columns
                    .iter()
                    .any(|column| column.0 == addition.column),
                "missing {}.{}",
                addition.table,
                addition.column
            );
        }
    }
    let _single_server = KhiveMcpServer::new(single).unwrap();
    assert_eq!(issue2768_tool_shape(single_observer.backend()), expected);

    let dir = tempfile::tempdir().unwrap();
    let tool_path = dir.path().join("tool.db");
    issue2768_seed_tool_database(&tool_path, false);
    {
        let backend = StorageBackend::sqlite_for_test(&tool_path).unwrap();
        assert_eq!(issue2768_tool_shape(&backend), before);
    }
    let multi = build_registry_for_multi_backend_inner(
        issue2768_runtime_config(),
        &issue2768_multi_config(&dir.path().join("main.db"), &tool_path, false),
        None,
    )
    .await
    .unwrap();
    assert_eq!(
        issue2768_tool_shape(multi.per_pack_runtimes["tool"].backend()),
        expected
    );
    assert!(
        issue2768_tool_shape(multi.default_runtime.backend()).is_empty(),
        "tool DDL must stay on its assigned backend"
    );
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn issue2768_read_only_boot_refuses_missing_columns_and_accepts_current_schema() {
    for upgraded in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let tool_path = dir.path().join("tool-snapshot.db");
        issue2768_seed_tool_database(&tool_path, upgraded);
        #[cfg(unix)]
        freeze_snapshot_sidecars(&tool_path);
        let backend = std::sync::Arc::new(StorageBackend::sqlite_read_only(&tool_path).unwrap());
        let before = issue2768_tool_shape(&backend);
        let writes_before = backend.pool().writer_acquisition_snapshot();
        let runtime = KhiveRuntime::from_backend(backend.clone(), issue2768_runtime_config());
        let single = KhiveMcpServer::new(runtime);
        let multi = build_registry_for_multi_backend_inner(
            issue2768_runtime_config(),
            &issue2768_multi_config(&dir.path().join("main.db"), &tool_path, true),
            None,
        )
        .await;
        if upgraded {
            assert!(
                single.is_ok(),
                "compatible read-only single boot must succeed: {:?}",
                single.err()
            );
            let multi = multi.unwrap();
            let tool = multi.per_pack_runtimes["tool"].backend();
            assert_eq!(issue2768_tool_shape(tool), before);
            assert_eq!(
                tool.pool().writer_acquisition_snapshot(),
                khive_db::pool::WriterAcquisitionSnapshot::default()
            );
        } else {
            let single_message = match single {
                Ok(_) => panic!("old read-only schema must refuse single boot"),
                Err(error) => error.to_string(),
            };
            let multi_message = match multi {
                Ok(_) => panic!("old read-only schema must refuse multi boot"),
                Err(error) => error.to_string(),
            };
            for message in [single_message, multi_message] {
                assert!(message.contains("tool"), "{message}");
                assert!(
                    message.contains("read-only schema validation failed"),
                    "{message}"
                );
                for column in khive_pack_tool::vocab::TOOL_SCHEMA_COLUMN_ADDITIONS {
                    assert!(
                        message.contains(&format!("{}.{}", column.table, column.column)),
                        "{message}"
                    );
                }
            }
        }
        assert_eq!(issue2768_tool_shape(&backend), before);
        assert_eq!(backend.pool().writer_acquisition_snapshot(), writes_before);
    }
}

#[cfg(feature = "test-channel-timing")]
mod telegram_heartbeat_tests {
    use super::super::telegram::heartbeat_test_seam;
    use super::*;
    use chrono::DateTime;
    use khive_channel::ChannelError;
    use khive_channel_telegram::test_support::{TelegramPollStep, TelegramScriptedFixture};
    use serde_json::json;
    use std::future::Future;
    use std::pin::Pin;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use std::task::Poll;
    use std::time::{Duration, Instant};
    use tokio_util::sync::CancellationToken;

    const OPERATIONAL: &str = khive_pack_comm::CHANNEL_HEALTH_NAMESPACE;

    fn update(id: i64, text: &str, sender: i64) -> serde_json::Value {
        json!({"update_id": id, "message": {
            "message_id": id, "date": 1_700_000_000,
            "chat": {"id": 555}, "from": {"id": sender}, "text": text
        }})
    }

    fn registry() -> (KhiveRuntime, khive_runtime::VerbRegistry) {
        let runtime = KhiveRuntime::memory().unwrap();
        let mut builder = khive_runtime::VerbRegistryBuilder::new();
        khive_runtime::PackRegistry::register_packs(
            &["kg".into(), "comm".into()],
            runtime.clone(),
            &mut builder,
        )
        .unwrap();
        (runtime, builder.build().unwrap())
    }

    // Self-waking polls prevent Tokio's paused clock from advancing while a real
    // SQLite/blocking operation is pending. The wall bound is only a safety guard.
    async fn ready<T>(future: impl Future<Output = T>) -> T {
        let mut future = Box::pin(future);
        let deadline = Instant::now() + Duration::from_secs(20);
        std::future::poll_fn(|cx| {
            assert!(
                Instant::now() < deadline,
                "fixture operation did not settle"
            );
            match future.as_mut().poll(cx) {
                Poll::Ready(value) => Poll::Ready(value),
                Poll::Pending => {
                    cx.waker().wake_by_ref();
                    Poll::Pending
                }
            }
        })
        .await
    }

    async fn drive(mut future: Pin<&mut impl Future<Output = ()>>, done: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(20);
        std::future::poll_fn(|cx| {
            assert!(
                Instant::now() < deadline,
                "actual poll loop missed its boundary"
            );
            if done() {
                return Poll::Ready(());
            }
            assert!(
                future.as_mut().poll(cx).is_pending(),
                "loop exited before cancellation"
            );
            if done() {
                Poll::Ready(())
            } else {
                cx.waker().wake_by_ref();
                Poll::Pending
            }
        })
        .await
    }

    async fn poll_once(mut future: Pin<&mut impl Future<Output = ()>>) {
        std::future::poll_fn(|cx| {
            assert!(future.as_mut().poll(cx).is_pending());
            Poll::Ready(())
        })
        .await
    }

    async fn health(registry: &khive_runtime::VerbRegistry, namespace: &str) -> serde_json::Value {
        ready(registry.dispatch("comm.health", json!({"namespace": namespace})))
            .await
            .unwrap()
    }

    fn channel(health: &serde_json::Value, slug: &str) -> serde_json::Value {
        health["channels"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["channel_kind"] == "telegram" && row["channel_slug"] == slug)
            .unwrap_or_else(|| panic!("missing Telegram heartbeat for {slug}: {health}"))
            .clone()
    }

    async fn notes(runtime: &KhiveRuntime, namespace: &str) -> serde_json::Value {
        let token = runtime
            .authorize(Namespace::parse(namespace).unwrap())
            .unwrap();
        let page = ready(runtime.notes(&token).unwrap().query_notes(
            namespace,
            None,
            khive_storage::types::PageRequest {
                limit: 1000,
                offset: 0,
            },
        ))
        .await
        .unwrap();
        serde_json::to_value(page.items).unwrap()
    }

    async fn edges(runtime: &KhiveRuntime) -> serde_json::Value {
        let rows = ready(async {
            runtime
                .sql()
                .reader()
                .await
                .unwrap()
                .query_all(khive_storage::types::SqlStatement {
                    sql: "SELECT * FROM graph_edges ORDER BY id".into(),
                    params: vec![],
                    label: Some("telegram_heartbeat_read_only_edges".into()),
                })
                .await
                .unwrap()
        })
        .await;
        serde_json::to_value(rows).unwrap()
    }

    fn count(completed: &AtomicUsize) -> usize {
        completed.load(Ordering::SeqCst)
    }

    #[tokio::test(start_paused = true)]
    #[serial_test::serial(config_ledger)]
    async fn completed_polls_report_success_independently_of_ingest_and_offset() {
        let (runtime, registry) = registry();
        let mut steps = vec![
            TelegramPollStep::updates(vec![]),
            TelegramPollStep::updates(vec![update(10, "accepted", 555)]),
            TelegramPollStep::updates(vec![update(11, "filtered", 999)]),
        ];
        steps.extend((0..5).map(|_| TelegramPollStep::updates(vec![update(12, "", 555)])));
        let fixture = TelegramScriptedFixture::new("held", steps);
        let shutdown = CancellationToken::new();
        let completed = Arc::new(AtomicUsize::new(0));
        let adapter = fixture.channel();
        let channels = isolated_test_registry(adapter.clone());
        let mut task = Box::pin(heartbeat_test_seam::COMPLETED.scope(
            completed.clone(),
            telegram_poll_loop_registered(
                adapter,
                channels,
                registry.clone(),
                "messages".into(),
                "actor:receiver".into(),
                shutdown.clone(),
            ),
        ));
        let initial_clock = tokio::time::Instant::now();
        for index in 0..8 {
            drive(task.as_mut(), || {
                fixture.requested_offsets().len() == index + 1
            })
            .await;
            fixture.release_next();
            drive(task.as_mut(), || count(&completed) == index + 1).await;
            let row = channel(&health(&registry, OPERATIONAL).await, "held");
            assert!(
                row["last_success_at"].is_string(),
                "every Ok page is a poll success"
            );
            assert_eq!(row["consecutive_failures"], 0);
            assert!(row["poll_interval_secs"].is_null());
            assert!(row["stalled"].is_null());
            assert!(row["no_success_age_secs"].is_u64());
            let expected = match index {
                0 => (None, None),
                1 => (Some(11), None),
                2 => (Some(12), None),
                3..=6 => (Some(12), Some(13)),
                7 => (Some(13), None),
                _ => unreachable!(),
            };
            assert_eq!(
                fixture.offsets(),
                expected,
                "actual adapter offset at page {index}"
            );
            assert_eq!(row["held_messages"], u64::from((3..=6).contains(&index)));
            if (3..=6).contains(&index) {
                assert_eq!(row["consecutive_held_polls"], index - 2);
            }
            if index == 7 {
                assert_eq!(row["consecutive_held_polls"], 0);
                assert!(row["last_quarantined_after_hold_at"].is_string());
            }
            assert_eq!(
                tokio::time::Instant::now(),
                initial_clock,
                "no success sleep"
            );
        }
        drive(task.as_mut(), || fixture.requested_offsets().len() == 9).await;
        assert_eq!(
            fixture.requested_offsets(),
            vec![
                None,
                None,
                Some(11),
                Some(12),
                Some(12),
                Some(12),
                Some(12),
                Some(12),
                Some(13)
            ]
        );
        let stored = notes(&runtime, "messages").await;
        let messages: Vec<_> = stored
            .as_array()
            .unwrap()
            .iter()
            .filter(|row| row["kind"] == "message")
            .collect();
        assert_eq!(
            messages.len(),
            2,
            "accepted message plus one durable quarantine"
        );
        assert_eq!(
            messages
                .iter()
                .filter(|row| row["properties"]["external_id"] == "tg:555:10")
                .count(),
            1
        );
        let quarantined = messages
            .iter()
            .find(|row| row["properties"]["external_id"] == "tg:555:12")
            .unwrap();
        assert_eq!(quarantined["properties"]["quarantined"], "true");
        assert_eq!(quarantined["properties"]["quarantine_failed_polls"], "5");
        shutdown.cancel();
        ready(task).await;
    }

    #[tokio::test(start_paused = true)]
    #[serial_test::serial(config_ledger)]
    async fn failed_polls_keep_last_success_and_report_elapsed_age() {
        let (runtime, registry) = registry();
        let fixture = TelegramScriptedFixture::new(
            "failures",
            vec![
                TelegramPollStep::updates(vec![update(70, "age fixture message", 555)]),
                TelegramPollStep::failure(ChannelError::Transport(
                    "private transport detail".into(),
                )),
                TelegramPollStep::failure(ChannelError::Auth("private auth detail".into())),
            ],
        );
        let shutdown = CancellationToken::new();
        let completed = Arc::new(AtomicUsize::new(0));
        let adapter = fixture.channel();
        let channels = isolated_test_registry(adapter.clone());
        let mut task = Box::pin(heartbeat_test_seam::COMPLETED.scope(
            completed.clone(),
            telegram_poll_loop_registered(
                adapter,
                channels,
                registry.clone(),
                "messages".into(),
                "actor:receiver".into(),
                shutdown.clone(),
            ),
        ));
        drive(task.as_mut(), || fixture.requested_offsets().len() == 1).await;
        fixture.release_next();
        drive(task.as_mut(), || count(&completed) == 1).await;
        let success = channel(&health(&registry, OPERATIONAL).await, "failures");
        for index in 1..=2 {
            drive(task.as_mut(), || {
                fixture.requested_offsets().len() == index + 1
            })
            .await;
            fixture.release_next();
            drive(task.as_mut(), || count(&completed) == index + 1).await;
            let row = channel(&health(&registry, OPERATIONAL).await, "failures");
            assert_eq!(row["last_success_at"], success["last_success_at"]);
            assert_eq!(row["consecutive_failures"], index);
            assert_eq!(
                row["last_error"]["class"],
                if index == 1 { "transport" } else { "auth" }
            );
            assert_eq!(row["last_error"]["message"], "Telegram poll failed");
            assert!(!row.to_string().contains("private"));
            assert!(row["stalled"].is_null());
            if index == 1 {
                tokio::time::advance(Duration::from_secs(5)).await;
            }
        }
        let before = notes(&runtime, OPERATIONAL).await;
        let messages_before = notes(&runtime, "messages").await;
        assert!(!messages_before.as_array().unwrap().is_empty());
        let edges_before = edges(&runtime).await;
        tokio::time::resume();
        let initial = health(&registry, OPERATIONAL).await;
        let first_age = channel(&initial, "failures")["no_success_age_secs"]
            .as_u64()
            .unwrap();
        let success_at =
            DateTime::parse_from_rfc3339(success["last_success_at"].as_str().unwrap()).unwrap();
        let mut grew = false;
        for _ in 0..50 {
            let observation = health(&registry, OPERATIONAL).await;
            let row = channel(&observation, "failures");
            let as_of =
                DateTime::parse_from_rfc3339(observation["as_of"].as_str().unwrap()).unwrap();
            let expected = (as_of - success_at).num_seconds() as u64;
            assert_eq!(row["no_success_age_secs"], expected);
            assert_eq!(row["last_success_at"], success["last_success_at"]);
            if expected > first_age {
                grew = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert!(
            grew,
            "real UTC no-success age must grow while the failed loop is parked"
        );
        assert_eq!(notes(&runtime, OPERATIONAL).await, before);
        assert_eq!(notes(&runtime, "messages").await, messages_before);
        assert_eq!(edges(&runtime).await, edges_before);
        shutdown.cancel();
        ready(task).await;

        let never = TelegramScriptedFixture::new(
            "never",
            vec![TelegramPollStep::failure(ChannelError::Transport(
                "never connected".into(),
            ))],
        );
        let cancel = CancellationToken::new();
        let done = Arc::new(AtomicUsize::new(0));
        let adapter = never.channel();
        let channels = isolated_test_registry(adapter.clone());
        let mut task = Box::pin(heartbeat_test_seam::COMPLETED.scope(
            done.clone(),
            telegram_poll_loop_registered(
                adapter,
                channels,
                registry.clone(),
                "messages".into(),
                "actor:receiver".into(),
                cancel.clone(),
            ),
        ));
        drive(task.as_mut(), || never.requested_offsets().len() == 1).await;
        never.release_next();
        drive(task.as_mut(), || count(&done) == 1).await;
        let row = channel(&health(&registry, OPERATIONAL).await, "never");
        assert_eq!(row["consecutive_failures"], 1);
        assert!(row["last_success_at"].is_null());
        assert!(row["no_success_age_secs"].is_null());
        cancel.cancel();
        ready(task).await;
    }

    #[tokio::test(start_paused = true)]
    #[serial_test::serial(config_ledger)]
    async fn poll_timing_and_cancellation_preserve_heartbeat_and_offsets() {
        let (runtime, registry) = registry();
        let fixture = TelegramScriptedFixture::new(
            "timing",
            vec![
                TelegramPollStep::updates(vec![update(20, "delivered", 555)]),
                TelegramPollStep::failure(ChannelError::Transport("offline".into())),
            ],
        );
        let cancel = CancellationToken::new();
        let done = Arc::new(AtomicUsize::new(0));
        let adapter = fixture.channel();
        let channels = isolated_test_registry(adapter.clone());
        let mut task = Box::pin(heartbeat_test_seam::COMPLETED.scope(
            done.clone(),
            telegram_poll_loop_registered(
                adapter,
                channels,
                registry.clone(),
                "messages".into(),
                "actor:receiver".into(),
                cancel.clone(),
            ),
        ));
        let start = tokio::time::Instant::now();
        drive(task.as_mut(), || fixture.requested_offsets().len() == 1).await;
        fixture.release_next();
        drive(task.as_mut(), || count(&done) == 1).await;
        drive(task.as_mut(), || fixture.requested_offsets().len() == 2).await;
        assert_eq!(
            tokio::time::Instant::now(),
            start,
            "success does not add delay"
        );
        fixture.release_next();
        drive(task.as_mut(), || count(&done) == 2).await;
        tokio::time::advance(Duration::from_millis(4999)).await;
        poll_once(task.as_mut()).await;
        assert_eq!(
            fixture.requested_offsets().len(),
            2,
            "error waits the full five seconds"
        );
        tokio::time::advance(Duration::from_millis(1)).await;
        drive(task.as_mut(), || fixture.requested_offsets().len() == 3).await;
        assert_eq!(tokio::time::Instant::now() - start, Duration::from_secs(5));
        let before = notes(&runtime, OPERATIONAL).await;
        cancel.cancel();
        ready(task).await;
        assert_eq!(fixture.dropped_pending(), 1);
        assert_eq!(count(&done), 2);
        assert_eq!(fixture.offsets(), (Some(21), None));
        assert_eq!(notes(&runtime, OPERATIONAL).await, before);

        // Cancel during the selected response's poll, after select checked its
        // cancel-first branch. The selected batch must finish its real writes.
        let selected_cancel = CancellationToken::new();
        let signal = selected_cancel.clone();
        let selected = TelegramScriptedFixture::new(
            "selected",
            vec![
                TelegramPollStep::updates(vec![update(30, "selected batch", 555)])
                    .after_response(move || signal.cancel()),
            ],
        );
        let done = Arc::new(AtomicUsize::new(0));
        let adapter = selected.channel();
        let channels = isolated_test_registry(adapter.clone());
        let mut task = Box::pin(heartbeat_test_seam::COMPLETED.scope(
            done.clone(),
            telegram_poll_loop_registered(
                adapter,
                channels,
                registry.clone(),
                "messages".into(),
                "actor:receiver".into(),
                selected_cancel.clone(),
            ),
        ));
        drive(task.as_mut(), || selected.requested_offsets().len() == 1).await;
        selected.release_next();
        ready(task).await;
        assert!(selected_cancel.is_cancelled());
        assert_eq!(count(&done), 1);
        assert_eq!(selected.offsets(), (Some(31), None));
        assert_eq!(selected.dropped_pending(), 0);
        assert!(
            channel(&health(&registry, OPERATIONAL).await, "selected")["last_success_at"]
                .is_string()
        );
        assert!(notes(&runtime, "messages")
            .await
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["properties"]["external_id"] == "tg:555:30"));
    }

    #[tokio::test(start_paused = true)]
    #[serial_test::serial(config_ledger)]
    async fn heartbeat_routes_by_comm_backend_operational_namespace_and_slug() {
        let backend = |name: &str| BackendConfig {
            name: name.into(),
            kind: BackendKind::Memory,
            path: None,
            cache_mb: None,
            journal_mode: None,
            wal_ceiling_bytes: None,
            disk_reserve_bytes: None,
            disk_guard_deadline_ms: None,
            served_kinds: None,
            read_only: false,
        };
        let config = KhiveConfig {
            backends: vec![backend("main"), backend("comm-store")],
            packs: HashMap::from([(
                "comm".into(),
                khive_runtime::PackConfig {
                    backend: "comm-store".into(),
                    verbs_disabled: vec![],
                    no_embed: false,
                },
            )]),
            ..KhiveConfig::default()
        };
        let directory = tempfile::tempdir().unwrap();
        let mut base = base_runtime_config_for_multi_backend();
        base.db_path = Some(directory.path().join("config-anchor.db"));
        let multi = ready(build_registry_for_multi_backend_inner(base, &config, None))
            .await
            .unwrap();
        let main = multi.default_runtime.clone();
        let comm = multi.per_pack_runtimes["comm"].clone();
        let registry = multi.registry.clone();
        assert_ne!(main.backend_id(), comm.backend_id());
        for (slug, id) in [("alpha", 40), ("beta", 40)] {
            let fixture = TelegramScriptedFixture::new(
                slug,
                vec![TelegramPollStep::updates(vec![update(id, slug, 555)])],
            );
            let cancel = CancellationToken::new();
            let done = Arc::new(AtomicUsize::new(0));
            let adapter = fixture.channel();
            let channels = isolated_test_registry(adapter.clone());
            let mut task = Box::pin(heartbeat_test_seam::COMPLETED.scope(
                done.clone(),
                telegram_poll_loop_registered(
                    adapter,
                    channels,
                    registry.clone(),
                    "message-tenant".into(),
                    "actor:receiver".into(),
                    cancel.clone(),
                ),
            ));
            drive(task.as_mut(), || fixture.requested_offsets().len() == 1).await;
            fixture.release_next();
            drive(task.as_mut(), || count(&done) == 1).await;
            assert_eq!(fixture.offsets(), (Some(id + 1), None));
            cancel.cancel();
            ready(task).await;
        }
        let local = health(&registry, OPERATIONAL).await;
        assert_eq!(local["channels"].as_array().unwrap().len(), 2);
        let alpha = channel(&local, "alpha");
        let beta = channel(&local, "beta");
        assert!(alpha["last_success_at"].is_string());
        assert!(beta["last_success_at"].is_string());
        assert!(notes(&main, OPERATIONAL)
            .await
            .as_array()
            .unwrap()
            .is_empty());
        let comm_rows = notes(&comm, OPERATIONAL).await;
        assert_eq!(
            comm_rows
                .as_array()
                .unwrap()
                .iter()
                .filter(|row| row["kind"] == "channel_health")
                .count(),
            2
        );
        assert_eq!(
            notes(&comm, "message-tenant")
                .await
                .as_array()
                .unwrap()
                .iter()
                .filter(|row| row["kind"] == "message")
                .count(),
            2
        );
        assert!(notes(&main, "message-tenant")
            .await
            .as_array()
            .unwrap()
            .is_empty());
        let messages = notes(&comm, "message-tenant").await;
        let stored_slugs: std::collections::BTreeSet<_> = messages
            .as_array()
            .unwrap()
            .iter()
            .filter(|row| row["kind"] == "message")
            .map(|row| {
                assert_eq!(row["properties"]["external_id"], "tg:555:40");
                row["properties"]["channel_slug"]
                    .as_str()
                    .unwrap()
                    .to_string()
            })
            .collect();
        assert_eq!(
            stored_slugs,
            std::collections::BTreeSet::from(["alpha".into(), "beta".into()])
        );

        assert!(health(&registry, "message-tenant").await["channels"]
            .as_array()
            .unwrap()
            .is_empty());

        // The existing trusted internal writer can use another authorized
        // namespace, while scoped health never substitutes operational rows.
        ready(registry.dispatch(
            "comm.heartbeat",
            json!({
                "namespace": "tenant-health", "channel_kind": "telegram", "channel_slug": "alpha",
                "outcome": "failure", "error_class": "transport", "error_message": "tenant fixture"
            }),
        ))
        .await
        .unwrap();
        let tenant = health(&registry, "tenant-health").await;
        assert_eq!(tenant["channels"].as_array().unwrap().len(), 1);
        let tenant_alpha = channel(&tenant, "alpha");
        assert!(tenant_alpha["last_success_at"].is_null());
        assert_eq!(tenant_alpha["consecutive_failures"], 1);
        let after = channel(&health(&registry, OPERATIONAL).await, "alpha");
        assert_eq!(after["last_success_at"], alpha["last_success_at"]);
        assert_eq!(after["consecutive_failures"], alpha["consecutive_failures"]);
        assert_eq!(notes(&comm, OPERATIONAL).await, comm_rows);
    }

    #[tokio::test]
    #[serial_test::serial(config_ledger)]
    async fn client_and_read_only_startup_do_not_start_heartbeat_work() {
        use clap::Parser;
        let (writable, _) = registry();
        let writable_server =
            KhiveMcpServer::with_packs(writable.clone(), &["kg".into(), "comm".into()]).unwrap();
        let client = Args::parse_from(["mcp"]);
        let daemon = Args::parse_from(["mcp", "--daemon"]);
        let prepare_and_start = |server: &KhiveMcpServer, args: &Args| {
            let prepared = prepare_telegram_channel(server, args, is_persistent_daemon(args));
            assert!(
                prepared.is_none(),
                "the constructor probe installs no adapter"
            );
            spawn_telegram_channel_loops_if_daemon_registered(
                server,
                args,
                prepared,
                Arc::default(),
            );
        };
        let observed = Arc::new(AtomicUsize::new(0));
        let before = notes(&writable, OPERATIONAL).await;
        heartbeat_test_seam::with_constructor_probe(observed.clone(), || {
            prepare_and_start(&writable_server, &client);
        });
        assert_eq!(
            count(&observed),
            0,
            "client refuses both loops before transport construction"
        );
        assert_eq!(notes(&writable, OPERATIONAL).await, before);
        heartbeat_test_seam::with_constructor_probe(observed.clone(), || {
            prepare_and_start(&writable_server, &daemon);
        });
        assert_eq!(
            count(&observed),
            1,
            "writable daemon reaches the same constructor probe"
        );
        ready(writable_server.shutdown_audit_batch())
            .await
            .expect("writable startup audit settlement succeeds");

        let directory = tempfile::tempdir().unwrap();
        let config = RuntimeConfig {
            db_path: Some(directory.path().join("telegram-read-only.db")),
            packs: vec!["kg".into(), "comm".into()],
            ..RuntimeConfig::no_embeddings()
        };
        drop(KhiveRuntime::new(config.clone()).unwrap());
        #[cfg(unix)]
        freeze_snapshot_sidecars(config.db_path.as_ref().unwrap());
        let runtime = KhiveRuntime::new_readonly(config).unwrap();
        let server = KhiveMcpServer::new(runtime.clone()).unwrap();
        let before = notes(&runtime, OPERATIONAL).await;
        let observed = Arc::new(AtomicUsize::new(0));
        heartbeat_test_seam::with_constructor_probe(observed.clone(), || {
            prepare_and_start(&server, &daemon);
        });
        assert_eq!(count(&observed), 0, "read-only comm refuses both loops");
        assert_eq!(notes(&runtime, OPERATIONAL).await, before);
        ready(server.shutdown_audit_batch())
            .await
            .expect("read-only startup audit settlement succeeds");
        // A read-only blob backend may still admit the outbox. The existing
        // mixed-topology admission test preserves that independent behavior.
    }

    #[tokio::test(start_paused = true)]
    #[serial_test::serial(config_ledger)]
    async fn normal_poll_ages_legacy_quarantine_without_removing_live_rows() {
        use khive_storage::types::{SqlStatement, SqlValue};

        let (runtime, registry) = registry();
        let now = chrono::Utc::now().timestamp_micros();
        let mut retained = Vec::new();
        let mut expired_id = None;
        for (index, namespace, slug, expires) in [
            (0, "messages", "telegram", now - 1_000_000),
            (1, "messages", "telegram", now + 86_400_000_000),
            (2, "other-messages", "telegram", now - 1_000_000),
            (3, "messages", "another-adapter", now - 1_000_000),
        ] {
            let created = ready(registry.dispatch(
                "comm.ingest",
                json!({"namespace": namespace, "from": "telegram:quarantine",
                    "to": "actor:receiver", "content": "Inbound message quarantined",
                    "channel_kind": "telegram", "channel_slug": slug,
                    "external_id": format!("tg:legacy:{index}"),
                    "metadata": {"quarantined": "true"}}),
            ))
            .await
            .unwrap();
            let id: uuid::Uuid = created["full_id"].as_str().unwrap().parse().unwrap();
            // Use actual ingest for provenance, then place the stored row on
            // either side of the existing expiry predicate without clock races.
            let sql = runtime.sql();
            let mut writer = ready(sql.writer()).await.unwrap();
            assert_eq!(
                ready(writer.execute(SqlStatement {
                    sql: "UPDATE notes SET expires_at = ?1 WHERE id = ?2".into(),
                    params: vec![SqlValue::Integer(expires), SqlValue::Text(id.to_string())],
                    label: Some("telegram_legacy_quarantine_expiry_fixture".into()),
                }))
                .await
                .unwrap(),
                1
            );
            drop(writer);
            let token = runtime
                .authorize(Namespace::parse(namespace).unwrap())
                .unwrap();
            let stored = ready(
                runtime
                    .notes(&token)
                    .unwrap()
                    .get_note_including_deleted(id),
            )
            .await
            .unwrap()
            .unwrap();
            assert_eq!(stored.expires_at, Some(expires));
            assert_eq!(stored.properties.as_ref().unwrap()["channel_slug"], slug);
            if index == 0 {
                expired_id = Some(id);
            } else {
                retained.push((namespace, id, serde_json::to_value(stored).unwrap()));
            }
        }
        let fixture = TelegramScriptedFixture::new(
            "configured-alpha",
            vec![TelegramPollStep::updates(vec![])],
        );
        let cancel = CancellationToken::new();
        let done = Arc::new(AtomicUsize::new(0));
        let adapter = fixture.channel();
        let channels = isolated_test_registry(adapter.clone());
        let mut task = Box::pin(heartbeat_test_seam::COMPLETED.scope(
            done.clone(),
            telegram_poll_loop_registered(
                adapter,
                channels,
                registry.clone(),
                "messages".into(),
                "actor:receiver".into(),
                cancel.clone(),
            ),
        ));
        drive(task.as_mut(), || fixture.requested_offsets().len() == 1).await;
        fixture.release_next();
        drive(task.as_mut(), || count(&done) == 1).await;
        let token = runtime
            .authorize(Namespace::parse("messages").unwrap())
            .unwrap();
        assert!(
            ready(
                runtime
                    .notes(&token)
                    .unwrap()
                    .get_note_including_deleted(expired_id.unwrap())
            )
            .await
            .unwrap()
            .is_none(),
            "normal configured poll removes the expired kind-only legacy row"
        );
        for (namespace, id, before) in retained {
            let token = runtime
                .authorize(Namespace::parse(namespace).unwrap())
                .unwrap();
            let stored = ready(
                runtime
                    .notes(&token)
                    .unwrap()
                    .get_note_including_deleted(id),
            )
            .await
            .unwrap()
            .unwrap();
            assert_eq!(
                serde_json::to_value(stored).unwrap(),
                before,
                "unexpired or differently scoped row is untouched"
            );
        }
        assert!(
            channel(&health(&registry, OPERATIONAL).await, "configured-alpha")["last_success_at"]
                .is_string()
        );
        assert_eq!(fixture.offsets(), (None, None));
        cancel.cancel();
        ready(task).await;
    }

    #[tokio::test(start_paused = true)]
    #[serial_test::serial(config_ledger)]
    async fn configured_telegram_slug_delivers_existing_slugless_outbound_rows() {
        use super::super::outbox::{outbox_once, OutboxChannels, OutboxPolicy};
        use khive_channel::{Channel, ChannelRegistry};

        let (runtime, registry) = registry();
        // This is the real producer shape from before configured slug routing:
        // a pending outbound note without any channel_slug property.
        let sent = ready(registry.dispatch(
            "comm.send",
            json!({"namespace": "messages", "to": "telegram:maintainer-alpha",
                "content": "pending before the configured adapter starts"}),
        ))
        .await
        .unwrap();
        let id = sent["full_id"].as_str().unwrap();
        let before = notes(&runtime, "messages").await;
        let pending = before
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["id"] == id)
            .unwrap();
        assert_eq!(pending["properties"]["direction"], "outbound");
        assert!(pending["properties"].get("channel_slug").is_none());
        assert_ne!(pending["properties"]["delivery"], "delivered");

        let fixture = TelegramScriptedFixture::new("maintainer-alpha", vec![]);
        fixture.allow_outbound();
        assert_eq!(fixture.channel().slug(), "maintainer-alpha");
        let mut channels = ChannelRegistry::new();
        channels.register(fixture.channel());
        let namespace = Namespace::parse("messages").unwrap();
        let cancellation = CancellationToken::new();
        let mut pause_until = None;
        for expected_sends in [1, 1] {
            ready(outbox_once(
                OutboxChannels::Registered {
                    registry: &channels,
                    slug: "maintainer-alpha",
                },
                OutboxPolicy::Telegram(std::marker::PhantomData),
                &runtime,
                &namespace,
                &cancellation,
                &mut pause_until,
            ))
            .await
            .unwrap();
            assert_eq!(fixture.sent_messages().len(), expected_sends);
        }
        assert_eq!(
            fixture.sent_messages(),
            vec![(
                555,
                "pending before the configured adapter starts".to_string()
            )]
        );
        let after = notes(&runtime, "messages").await;
        let delivered = after
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["id"] == id)
            .unwrap();
        assert_eq!(delivered["properties"]["delivery"], "delivered");
        assert!(delivered["properties"].get("channel_slug").is_none());
        assert!(
            fixture.requested_offsets().is_empty(),
            "outbox delivery never polls Telegram"
        );
    }

    #[tokio::test(start_paused = true)]
    #[serial_test::serial(config_ledger)]
    async fn heartbeat_write_refusal_does_not_hold_a_released_batch() {
        #[derive(Debug)]
        struct HeartbeatGate {
            refuse: bool,
            calls: Arc<AtomicUsize>,
        }
        impl khive_runtime::Gate for HeartbeatGate {
            fn check(
                &self,
                request: &khive_runtime::GateRequest,
            ) -> Result<khive_runtime::GateDecision, khive_runtime::GateError> {
                if request.verb == "comm.heartbeat" {
                    self.calls.fetch_add(1, Ordering::SeqCst);
                    if self.refuse {
                        return Ok(khive_runtime::GateDecision::deny(
                            "heartbeat fixture refusal",
                        ));
                    }
                }
                Ok(khive_runtime::GateDecision::allow())
            }
        }
        for refuse in [false, true] {
            let runtime = KhiveRuntime::memory().unwrap();
            let observed = Arc::new(AtomicUsize::new(0));
            let mut builder = khive_runtime::VerbRegistryBuilder::new();
            builder.with_gate(Arc::new(HeartbeatGate {
                refuse,
                calls: observed.clone(),
            }));
            khive_runtime::PackRegistry::register_packs(
                &["kg".into(), "comm".into()],
                runtime.clone(),
                &mut builder,
            )
            .unwrap();
            let registry = builder.build().unwrap();
            let fixture = TelegramScriptedFixture::new(
                "best-effort",
                vec![TelegramPollStep::updates(vec![update(
                    60,
                    "durable despite heartbeat",
                    555,
                )])],
            );
            let cancel = CancellationToken::new();
            let done = Arc::new(AtomicUsize::new(0));
            let adapter = fixture.channel();
            let channels = isolated_test_registry(adapter.clone());
            let mut task = Box::pin(heartbeat_test_seam::COMPLETED.scope(
                done.clone(),
                telegram_poll_loop_registered(
                    adapter,
                    channels,
                    registry.clone(),
                    "messages".into(),
                    "actor:receiver".into(),
                    cancel.clone(),
                ),
            ));
            let start = tokio::time::Instant::now();
            drive(task.as_mut(), || fixture.requested_offsets().len() == 1).await;
            fixture.release_next();
            drive(task.as_mut(), || count(&done) == 1).await;
            assert_eq!(
                count(&observed),
                1,
                "actual heartbeat passed through the selective Gate"
            );
            assert_eq!(fixture.offsets(), (Some(61), None));
            assert_eq!(tokio::time::Instant::now(), start);
            assert_eq!(
                notes(&runtime, "messages")
                    .await
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter(|row| row["properties"]["external_id"] == "tg:555:60")
                    .count(),
                1
            );
            let state = health(&registry, OPERATIONAL).await;
            assert_eq!(
                state["channels"].as_array().unwrap().len(),
                usize::from(!refuse)
            );
            cancel.cancel();
            ready(task).await;
        }
    }
}
