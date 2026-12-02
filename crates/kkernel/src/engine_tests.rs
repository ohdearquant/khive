use super::*;
use tempfile::TempDir;

// Engine tests must be hermetic: with `db: None` the command resolves to the
// operator's real `~/.khive/khive.db` and runs migration writes against
// it. Always point tests at a throwaway temp DB (review #531). Keep the
// returned TempDir alive for the test's duration.
fn temp_db() -> (TempDir, Option<std::path::PathBuf>) {
    let tmp = TempDir::new().expect("temp dir");
    let path = tmp.path().join("engine_test.db");
    let runtime = KhiveRuntime::new(RuntimeConfig {
        db_path: Some(path.clone()),
        volume_lock_dir: Some(tmp.path().join("volume-locks")),
        ..RuntimeConfig::no_embeddings()
    })
    .expect("create and migrate engine test database");
    drop(runtime);
    // SQLite connection close is deferred, so the drop above can leave
    // writable `-wal`/`-shm` sidecars behind; the commands under test
    // open this database read-only, which accepts only the frozen
    // snapshot form. No engine test writes after this point.
    #[cfg(unix)]
    khive_storage::test_support::freeze_snapshot_sidecars(&path);
    (tmp, Some(path))
}

#[tokio::test]
async fn engine_list_empty_ok() {
    let (_tmp, db) = temp_db();
    let args = EngineListArgs { human: false, db };
    // Should not panic even when no models are registered yet.
    cmd_engine_list(args)
        .await
        .expect("engine list succeeds on empty registry");
}

#[tokio::test]
async fn engine_status_empty_ok() {
    let (_tmp, db) = temp_db();
    let args = EngineStatusArgs {
        engine: "mE5-small".into(),
        human: false,
        db,
    };
    cmd_engine_status(args)
        .await
        .expect("engine status succeeds on empty registry");
}

#[tokio::test]
async fn registered_model_keeps_the_seven_field_cli_projection() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("registered-model.db");
    let runtime = KhiveRuntime::new(RuntimeConfig {
        db_path: Some(path.clone()),
        volume_lock_dir: Some(temp.path().join("volume-locks")),
        ..RuntimeConfig::no_embeddings()
    })
    .unwrap();
    runtime
        .backend()
        .register_embedding_model("cli-engine", "cli-model", "v1", 384)
        .unwrap();
    let registry = runtime.list_embedding_models(None).await.unwrap();
    assert_eq!(registry.len(), 1);
    let activated_at = registry[0].activated_at;
    assert!(activated_at.is_some());
    drop(runtime);
    #[cfg(unix)]
    khive_storage::test_support::freeze_snapshot_sidecars(&path);

    let records = fetch_model_records(Some(&path), Some("cli-engine"))
        .await
        .unwrap();
    assert_eq!(
        serde_json::to_value(&records).unwrap(),
        serde_json::json!([{
            "engine_name": "cli-engine",
            "model_id": "cli-model",
            "key_version": "v1",
            "dimensions": 384,
            "status": "active",
            "activated_at": activated_at,
            "superseded_at": null,
        }]),
    );
}

#[test]
fn engine_migrate_returns_not_implemented() {
    let (_tmp, db) = temp_db();
    let args = EngineMigrateArgs {
        engine: "mE5-small".into(),
        to: Some("bge-small-en-v1.5".into()),
        resume: false,
        abort: false,
        db,
    };
    let err = cmd_engine_migrate(args).unwrap_err();
    let msg = err.to_string();
    assert!(
        msg.contains("not yet implemented"),
        "expected 'not yet implemented' in error, got: {msg}"
    );
    assert!(
        msg.contains("#2873"),
        "expected follow-up issue reference in error, got: {msg}"
    );
}

#[test]
fn engine_migrate_resume_returns_not_implemented() {
    let (_tmp, db) = temp_db();
    let args = EngineMigrateArgs {
        engine: "mE5-small".into(),
        to: None,
        resume: true,
        abort: false,
        db,
    };
    let err = cmd_engine_migrate(args).unwrap_err();
    assert!(err.to_string().contains("not yet implemented"));
}

#[test]
fn engine_migrate_abort_returns_not_implemented() {
    let (_tmp, db) = temp_db();
    let args = EngineMigrateArgs {
        engine: "mE5-small".into(),
        to: None,
        resume: false,
        abort: true,
        db,
    };
    let err = cmd_engine_migrate(args).unwrap_err();
    assert!(err.to_string().contains("not yet implemented"));
}

#[test]
fn built_in_engine_names_round_trip_and_pack_identities_do_not() {
    use lattice_embed::EmbeddingModel;
    for model in [
        EmbeddingModel::AllMiniLmL6V2,
        EmbeddingModel::MultilingualE5Small,
        EmbeddingModel::BgeSmallEnV15,
        EmbeddingModel::ParaphraseMultilingualMiniLmL12V2,
    ] {
        assert!(builtin_engine(&model.to_string()), "{model}");
        assert_eq!(
            engine_retire::vector_table_key(&model.to_string()),
            khive_runtime::config::sanitize_key(&model.to_string()),
            "the retirement names the table the runtime wrote"
        );
    }
    for name in ["memory_vectors", "cli-engine", "", "paraphrase"] {
        assert!(!builtin_engine(name), "{name:?}");
    }
}

#[test]
fn retire_selects_unconfigured_built_in_engines_and_refuses_configured_or_pack_ones() {
    use lattice_embed::EmbeddingModel;
    let registered_as = |name: &str, statuses: &[&str]| RegisteredEngine {
        engine_name: name.to_string(),
        statuses: statuses.iter().map(|status| status.to_string()).collect(),
    };
    let minilm = EmbeddingModel::AllMiniLmL6V2.to_string();
    let e5 = EmbeddingModel::MultilingualE5Small.to_string();
    let bge = EmbeddingModel::BgeSmallEnV15.to_string();
    let registered = vec![
        registered_as(&minilm, &["active"]),
        registered_as(&e5, &["active"]),
        registered_as(&bge, &["archived"]),
        registered_as("memory_vectors", &["active"]),
    ];
    let configured = vec![e5.clone()];

    assert_eq!(
        select_engines(&registered, &configured, &[]).unwrap(),
        vec![minilm.clone()],
        "only the unconfigured built-in engine still in service"
    );
    assert_eq!(
        select_engines(&registered, &configured, std::slice::from_ref(&minilm)).unwrap(),
        vec![minilm.clone()]
    );
    let configured_error =
        select_engines(&registered, &configured, std::slice::from_ref(&e5)).unwrap_err();
    assert!(
        configured_error.to_string().contains("still configured"),
        "{configured_error}"
    );
    let pack_error =
        select_engines(&registered, &configured, &["memory_vectors".to_string()]).unwrap_err();
    assert!(
        pack_error.to_string().contains("belong to a pack"),
        "{pack_error}"
    );
}

#[tokio::test]
async fn retire_removes_the_engine_the_configuration_dropped_and_keeps_the_rest() {
    use lattice_embed::EmbeddingModel;
    let tmp = TempDir::new().expect("temp dir");
    let path = tmp.path().join("retire.db");
    let kept = EmbeddingModel::MultilingualE5Small;
    let dropped = EmbeddingModel::AllMiniLmL6V2;
    let runtime = KhiveRuntime::new(RuntimeConfig {
        db_path: Some(path.clone()),
        volume_lock_dir: Some(tmp.path().join("volume-locks")),
        ..RuntimeConfig::no_embeddings()
    })
    .expect("create store");
    for model in [kept, dropped] {
        let name = model.to_string();
        runtime
            .backend()
            .register_embedding_model(
                &name,
                model.model_id(),
                model.key_version(),
                model.dimensions() as u32,
            )
            .expect("register");
        runtime
            .backend()
            .vectors_for_namespace(
                &khive_runtime::config::sanitize_key(&name),
                &name,
                model.dimensions(),
                "local",
            )
            .expect("vector table");
    }
    drop(runtime);
    let config = tmp.path().join("config.toml");
    std::fs::write(
        &config,
        format!("[[engines]]\nname = {:?}\ndims = 384\n", kept.to_string()),
    )
    .unwrap();
    let args = |apply| EngineRetireArgs {
        engines: Vec::new(),
        apply,
        busy_timeout_ms: 5_000,
        human: false,
        db: Some(path.to_string_lossy().into_owned()),
        config: Some(config.clone()),
    };
    let statuses = || {
        engine_retire::registered_engines(&path)
            .unwrap()
            .into_iter()
            .map(|engine| (engine.engine_name.clone(), engine.retired()))
            .collect::<Vec<_>>()
    };
    let tables = || {
        khive_db::extension::ensure_extensions_loaded();
        let conn = rusqlite::Connection::open(&path).unwrap();
        let mut stmt = conn
            .prepare("SELECT name FROM sqlite_master WHERE type = 'table' AND name IN (?1, ?2)")
            .unwrap();
        let names = stmt
            .query_map(
                [
                    format!(
                        "vec_{}",
                        khive_runtime::config::sanitize_key(&kept.to_string())
                    ),
                    format!(
                        "vec_{}",
                        khive_runtime::config::sanitize_key(&dropped.to_string())
                    ),
                ],
                |row| row.get::<_, String>(0),
            )
            .unwrap()
            .collect::<Result<std::collections::BTreeSet<_>, _>>()
            .unwrap();
        names
    };
    let both = tables();
    assert_eq!(both.len(), 2, "{both:?}");

    let (db, configured) = resolve_retire_target(&args(false)).expect("resolve");
    assert_eq!(
        std::fs::canonicalize(&db).unwrap(),
        std::fs::canonicalize(&path).unwrap()
    );
    assert_eq!(configured, vec![kept.to_string()]);
    let plan = retire_output(&args(false), &db, &configured).expect("dry run");
    assert_eq!(plan["applied"], false);
    assert_eq!(plan["engines"][0]["engine_name"], dropped.to_string());
    assert_eq!(plan["engines"].as_array().unwrap().len(), 1);
    assert_eq!(tables(), both, "the dry run writes nothing");

    cmd_engine_retire(args(true)).await.expect("retire");
    let mut expected = vec![(kept.to_string(), false), (dropped.to_string(), true)];
    expected.sort();
    assert_eq!(statuses(), expected);
    let left = tables();
    assert_eq!(
        left.into_iter().collect::<Vec<_>>(),
        vec![format!(
            "vec_{}",
            khive_runtime::config::sanitize_key(&kept.to_string())
        )]
    );

    let again = retire_output(&args(true), &db, &configured).expect("nothing left");
    assert_eq!(again["engines"].as_array().unwrap().len(), 0);
}

#[test]
fn drift_check_returns_not_implemented() {
    let (_tmp, db) = temp_db();
    let args = EngineDriftCheckArgs {
        engine: "mE5-small".into(),
        sample: 500,
        human: false,
        db,
    };
    let err = cmd_engine_drift_check(args).unwrap_err();
    let msg = err.to_string();
    assert!(
        msg.contains("not yet implemented"),
        "expected 'not yet implemented' in error, got: {msg}"
    );
    assert!(
        msg.contains("#2873"),
        "expected follow-up issue reference in error, got: {msg}"
    );
}
