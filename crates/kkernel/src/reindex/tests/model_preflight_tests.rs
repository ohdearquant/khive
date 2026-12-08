use super::*;

fn reindex_args(db: &std::path::Path, config: &std::path::Path) -> ReindexArgs {
    ReindexArgs {
        id: None,
        db: Some(db.to_str().unwrap().to_owned()),
        config: Some(config.to_path_buf()),
        model: None,
        batch_size: Some(100),
        keep_existing: false,
        stale_only: false,
        namespace: Some("local".into()),
        knowledge_only: false,
        no_knowledge: false,
        best_effort: false,
        no_sections: false,
        sections_only: false,
        rebuild_fts: false,
        fts_only: false,
        human: false,
    }
}

async fn has_note_fts_document(rt: &KhiveRuntime, id: Uuid) -> bool {
    let token = rt.authorize(Namespace::local()).expect("authorize");
    rt.text_for_notes(&token)
        .expect("FTS store")
        .get_document("local", id)
        .await
        .expect("read FTS")
        .is_some()
}

#[tokio::test]
async fn a_missing_model_refuses_the_run_before_any_write_and_names_where_it_looked() {
    if crate::test_process::run_in_child() {
        return;
    }

    let dir = tempfile::tempdir().expect("reindex fixture");
    let models = dir.path().join("models");
    std::env::set_var("LATTICE_MODEL_CACHE", &models);
    std::env::set_var("LATTICE_OFFLINE", "1");
    let db_path = dir.path().join("reindex.db");
    // An empty config keeps the default engine, as a fresh install does.
    let config = dir.path().join("khive.toml");
    std::fs::write(&config, "").expect("write config");

    let resolve_config = |no_embed| {
        resolve_runtime_config(RuntimeConfigInputs {
            db: db_path.to_str(),
            config: Some(&config),
            namespace: Namespace::local(),
            namespace_explicit: true,
            actor_explicit: false,
            no_embed,
            packs: None,
            brain_profile: None,
        })
        .expect("resolve reindex config")
    };

    let (note_id, model) = {
        let rt = KhiveRuntime::new(resolve_config(true)).expect("seed runtime");
        let token = rt.authorize(Namespace::local()).expect("authorize");
        let note = Note::new("local", "observation", "observation body for a reindex");
        let id = note.id;
        rt.notes(&token)
            .expect("note store")
            .upsert_note(note)
            .await
            .expect("seed observation");
        let model = KhiveRuntime::new(resolve_config(false))
            .expect("model runtime")
            .default_embedder_name()
            .to_owned();
        assert!(!model.is_empty(), "fixture must keep a default engine");
        (id, model)
    };

    let has_fts_document = || async {
        let rt = KhiveRuntime::new(resolve_config(true)).expect("verify runtime");
        has_note_fts_document(&rt, note_id).await
    };
    assert!(
        !has_fts_document().await,
        "fixture must start without an FTS document"
    );

    for (label, knowledge_only) in [("full run", false), ("knowledge only", true)] {
        let mut args = reindex_args(&db_path, &config);
        args.knowledge_only = knowledge_only;
        let error = format!(
            "{:#}",
            run_reindex(args)
                .await
                .expect_err("a run without its model must be refused")
        );
        assert!(
            error.contains(&format!(
                "embedding model `{model}` could not be loaded, so nothing was changed"
            )),
            "{label}: the refusal names the model: {error}"
        );
        assert!(
            error.contains(&models.display().to_string()),
            "{label}: the refusal names the directory the loader read: {error}"
        );
    }
    assert!(
        !has_fts_document().await,
        "a refused run must not reach the graph pass"
    );

    let mut fts_only = reindex_args(&db_path, &config);
    fts_only.fts_only = true;
    run_reindex(fts_only)
        .await
        .expect("an fts-only run needs no model");
    assert!(
        has_fts_document().await,
        "an fts-only run must still write the FTS document"
    );
}
