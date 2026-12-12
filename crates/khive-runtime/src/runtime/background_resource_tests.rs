use super::*;

fn config() -> RuntimeConfig {
    RuntimeConfig {
        db_path: None,
        warm_concurrency: 3,
        maintenance_concurrency: 2,
        ..RuntimeConfig::no_embeddings()
    }
}

#[test]
fn clones_core_and_detached_views_share_the_original_domain() {
    let runtime = KhiveRuntime::new(config()).expect("root runtime");
    let root = runtime.background_root().expect("external root");
    for view in [
        runtime.clone(),
        runtime.core(),
        runtime.detached_for_note_search_ann_provider(),
    ] {
        assert!(root.same_domain(&view.background_root().expect("retained external root")));
    }
    let other = KhiveRuntime::new(config()).expect("independent root");
    assert!(!root.same_domain(&other.background_root().unwrap()));
}

#[test]
fn assigned_backend_and_rebound_core_keep_the_main_domain() {
    let main = KhiveRuntime::new(config()).expect("main runtime");
    let root = main.background_root().unwrap();
    let secondary_config = RuntimeConfig {
        backend_id: BackendId::parse("secondary").expect("secondary backend id"),
        ..config()
    };
    let secondary = KhiveRuntime::try_from_backend_in_domain(
        Arc::new(StorageBackend::memory().unwrap()),
        secondary_config,
        root.clone(),
    )
    .unwrap()
    .with_core_backend(Arc::clone(&main.backend));
    assert!(root.same_domain(&secondary.background_root().unwrap()));
    assert!(root.same_domain(&secondary.core().background_root().unwrap()));
}

#[test]
fn background_view_cannot_keep_the_external_root_alive() {
    let runtime = KhiveRuntime::new(config()).expect("root runtime");
    let view = runtime.background_view();
    let control = view.background_resources_control();
    assert!(view.background_root().is_err());
    assert_eq!(view.background_domain().limits().warm(), 3);
    assert!(!control.is_closed());
    drop(runtime);
    assert!(
        control.is_closed(),
        "last external root closes despite the job view"
    );
}

#[test]
fn invalid_limits_and_injected_limit_mismatch_are_refused() {
    for (warm, maintenance) in [(0, 2), (3, 0), (usize::MAX, 2), (3, usize::MAX)] {
        let mut bad = config();
        bad.warm_concurrency = warm;
        bad.maintenance_concurrency = maintenance;
        assert!(matches!(
            KhiveRuntime::new(bad),
            Err(RuntimeError::InvalidInput(_))
        ));
    }
    let main = KhiveRuntime::new(config()).unwrap();
    let mut different = config();
    different.warm_concurrency += 1;
    assert!(matches!(
        KhiveRuntime::try_from_backend_in_domain(
            Arc::new(StorageBackend::memory().unwrap()),
            different,
            main.background_root().unwrap(),
        ),
        Err(RuntimeError::InvalidInput(_))
    ));
}
