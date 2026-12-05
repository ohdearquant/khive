// Included in project_selector::tests; shares its actual install and request fixture.

const PROJECT_MODEL: &str = "all-minilm-l6-v2";
struct ProjectCountingProvider(Arc<std::sync::atomic::AtomicUsize>);
struct ProjectEmbeddingService;

#[async_trait::async_trait]
impl khive_runtime::EmbedderProvider for ProjectCountingProvider {
    fn name(&self) -> &str {
        PROJECT_MODEL
    }
    fn dimensions(&self) -> usize {
        384
    }
    async fn build(
        &self,
    ) -> khive_runtime::RuntimeResult<Arc<dyn lattice_embed::EmbeddingService>> {
        self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(Arc::new(ProjectEmbeddingService))
    }
}

#[async_trait::async_trait]
impl lattice_embed::EmbeddingService for ProjectEmbeddingService {
    async fn embed(
        &self,
        texts: &[String],
        _: lattice_embed::EmbeddingModel,
    ) -> lattice_embed::Result<Vec<Vec<f32>>> {
        Ok(texts.iter().map(|_| vec![1.0; 384]).collect())
    }
    fn supports_model(&self, _: lattice_embed::EmbeddingModel) -> bool {
        true
    }
    fn name(&self) -> &'static str {
        "project-shared-model-fixture"
    }
}

fn embedding_fixture() -> (Fixture, Arc<std::sync::atomic::AtomicUsize>) {
    // Same claimed-file setup as the adjacent actual project-selector fixtures.
    unsafe { khive_db::pool::initialize_claimed_file_observer().unwrap() };
    let directory = tempfile::tempdir().unwrap();
    let base = std::fs::canonicalize(directory.path()).unwrap();
    let root = base.join("projects");
    let locks = base.join("locks");
    std::fs::create_dir(&root).unwrap();
    std::fs::create_dir(&locks).unwrap();
    let main = KhiveRuntime::new(RuntimeConfig {
        db_path: Some(base.join("main.db")),
        default_namespace: Namespace::parse("test").unwrap(),
        embedding_model: Some(lattice_embed::EmbeddingModel::AllMiniLmL6V2),
        packs: vec!["kg".into()],
        actor_id: Some(MAINTAINER.into()),
        volume_lock_dir: Some(locks),
        ..RuntimeConfig::no_embeddings()
    })
    .unwrap();
    let builds = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    main.try_register_embedder(ProjectCountingProvider(builds.clone()))
        .unwrap();
    main.finalize_embedding_engines().unwrap();
    (
        Fixture {
            _directory: directory,
            root,
            main,
        },
        builds,
    )
}

fn embedding_serving(fixture: &Fixture) -> Arc<ProjectServing> {
    let entries: Vec<_> = [("alpha", true), ("beta", true), ("lexical", false)]
        .into_iter()
        .map(|(name, embed)| {
            let mut config = entry(name, &fixture.root);
            config.embed = Some(embed);
            config
        })
        .collect();
    let registered = ProjectRegistry::load_for_runtime(
        &fixture.main,
        Some(fixture.root.to_str().unwrap()),
        &entries,
    );
    assert_eq!(registered.len(), 3);
    Arc::new(ProjectServing::new(registered.iter().map(|project| {
        crate::serve::project_install(project.clone(), &fixture.main).unwrap()
    })))
}

#[tokio::test]
async fn two_enabled_project_installs_share_one_cold_or_loaded_main_model() {
    for warm in [false, true] {
        let (fixture, builds) = embedding_fixture();
        let warmed = if warm {
            Some(fixture.main.embedder(PROJECT_MODEL).await.unwrap())
        } else {
            None
        };
        let serving = embedding_serving(&fixture);
        assert_eq!(
            builds.load(std::sync::atomic::Ordering::SeqCst),
            usize::from(warm)
        );
        let alpha = serving.get("alpha").unwrap().runtime();
        let beta = serving.get("beta").unwrap().runtime();
        let lexical = serving.get("lexical").unwrap().runtime();
        let (main, first, second) = tokio::join!(
            fixture.main.embedder(PROJECT_MODEL),
            alpha.embedder(PROJECT_MODEL),
            beta.embedder(PROJECT_MODEL)
        );
        let main = main.unwrap();
        assert!(Arc::ptr_eq(&main, &first.unwrap()));
        assert!(Arc::ptr_eq(&main, &second.unwrap()));
        if let Some(warmed) = warmed {
            assert!(Arc::ptr_eq(&main, &warmed));
        }
        assert!(Arc::ptr_eq(
            &main,
            &alpha.core().embedder(PROJECT_MODEL).await.unwrap()
        ));
        assert!(Arc::ptr_eq(
            &main,
            &beta.core().embedder(PROJECT_MODEL).await.unwrap()
        ));
        assert_eq!(builds.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert!(lexical.registered_embedding_model_names().is_empty());
        assert!(lexical.core().registered_embedding_model_names().is_empty());
        assert!(matches!(
            lexical.embedder(PROJECT_MODEL).await,
            Err(khive_runtime::RuntimeError::UnknownModel(_))
        ));
    }
}

#[tokio::test]
async fn shared_project_models_preserve_vector_isolation_and_disabled_lexical_dispatch() {
    let (fixture, builds) = embedding_fixture();
    let serving = embedding_serving(&fixture);
    let server = server(&fixture, serving.clone());
    let runtimes = [
        fixture.main.core(),
        serving.get("alpha").unwrap().runtime().core(),
        serving.get("beta").unwrap().runtime().core(),
    ];
    let mut ids = Vec::new();
    for (selector, name) in [
        (None, "Main vector isolation"),
        (Some("alpha"), "Alpha vector isolation"),
        (Some("beta"), "Beta vector isolation"),
    ] {
        ids.push(uuid::Uuid::parse_str(&create_concept(&server, name, selector).await).unwrap());
    }
    let identity =
        khive_runtime::NamedVectorIdentity::new("project_cache_probe", "project-probe", 4).unwrap();
    let mut named = Vec::new();
    for (runtime, id) in runtimes.iter().zip(&ids) {
        let token = runtime.authorize(Namespace::local()).unwrap();
        let vectors = runtime
            .vectors_for_named_identity(&token, &identity)
            .await
            .unwrap();
        vectors
            .insert(
                *id,
                khive_types::SubstrateKind::Entity,
                "local",
                "probe",
                vec![vec![1.0; 4]],
            )
            .await
            .unwrap();
        named.push(vectors);
    }
    for (index, runtime) in runtimes.iter().enumerate() {
        let token = runtime.authorize(Namespace::local()).unwrap();
        // Default public dispatch writes to local; the fixture's configured
        // test namespace is gate context, not the record's storage partition.
        let stored = runtime.get_entity(&token, ids[index]).await.unwrap();
        assert_eq!(stored.namespace, "local");
        let vectors = runtime.vectors_for_model(&token, PROJECT_MODEL).unwrap();
        let hits = vectors
            .score_candidates(
                &vec![1.0; 384],
                &ids,
                Some(khive_types::SubstrateKind::Entity),
            )
            .await
            .unwrap();
        assert_eq!(
            hits.iter().map(|hit| hit.subject_id).collect::<Vec<_>>(),
            vec![ids[index]],
            "only this store's actual create was embedded"
        );
        let hits = named[index]
            .score_candidates(&[1.0; 4], &ids, Some(khive_types::SubstrateKind::Entity))
            .await
            .unwrap();
        assert_eq!(
            hits.iter().map(|hit| hit.subject_id).collect::<Vec<_>>(),
            vec![ids[index]]
        );
    }
    assert!(!Arc::ptr_eq(&named[0], &named[1]));
    assert!(!Arc::ptr_eq(&named[1], &named[2]));
    assert_eq!(builds.load(std::sync::atomic::Ordering::SeqCst), 1);
    let lexical_id = create_concept(&server, "Unique lexical plover", Some("lexical")).await;
    let lexical = request(
        &server,
        r#"search(query="Unique lexical plover", kind="entity", project="lexical")"#,
    )
    .await;
    assert_eq!(lexical["ok"], true, "{lexical}");
    assert!(hit_ids(&lexical).contains(&lexical_id), "{lexical}");
    assert_eq!(
        builds.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "disabled install must not load another model"
    );
}
