use super::*;
use tokio::sync::Notify;

async fn create(
    rt: &KhiveRuntime,
    tok: &NamespaceToken,
) -> crate::error::RuntimeResult<crate::KeyedEntityCreate> {
    let aliases = crate::EntityAliasChange::replace(&["indexed alias".to_owned()])?;
    rt.create_keyed_entity_with_post_commit_report(
        tok,
        "concept",
        "k",
        None,
        "indexed entity",
        None,
        None,
        vec![],
        &aliases,
    )
    .await
}

#[derive(Clone)]
struct FailingSibling {
    other_entered: Arc<Notify>,
    panic: bool,
}

#[async_trait]
impl EmbedderProvider for FailingSibling {
    fn name(&self) -> &str {
        "keyed-failing-sibling"
    }
    fn dimensions(&self) -> usize {
        4
    }
    async fn build(&self) -> crate::error::RuntimeResult<Arc<dyn EmbeddingService>> {
        Ok(Arc::new(self.clone()))
    }
}

#[async_trait]
impl EmbeddingService for FailingSibling {
    async fn embed(
        &self,
        _: &[String],
        _: EmbeddingModel,
    ) -> std::result::Result<Vec<Vec<f32>>, EmbedError> {
        self.other_entered.notified().await;
        if self.panic {
            panic!("keyed provider panic fixture");
        }
        Err(EmbedError::InferenceFailed(
            "keyed provider error fixture".into(),
        ))
    }
    fn name(&self) -> &'static str {
        "keyed-failing-sibling"
    }
    fn supports_model(&self, _: EmbeddingModel) -> bool {
        true
    }
}

async fn sibling_error(panic: bool) -> RuntimeError {
    let rt = rt();
    let tok = NamespaceToken::for_namespace(Namespace::parse("keyed-provider-error").unwrap());
    let (parked, _release, entered) = ParkedVecProvider::new("keyed-first-sibling", 4);
    rt.register_embedder(parked);
    rt.register_embedder(FailingSibling {
        other_entered: entered,
        panic,
    });
    let result = tokio::time::timeout(std::time::Duration::from_secs(10), create(&rt, &tok))
        .await
        .expect("the second provider settled while the first waited for release");
    assert!(rt
        .get_entity_by_key(&tok, "concept", "k")
        .await
        .unwrap()
        .is_none());
    result.unwrap_err()
}

#[tokio::test]
async fn keyed_create_reports_failure_while_first_provider_is_waiting() {
    assert!(
        matches!(sibling_error(false).await, RuntimeError::Embedding(EmbedError::InferenceFailed(message)) if message == "keyed provider error fixture")
    );
}

#[tokio::test]
async fn keyed_create_converts_provider_task_panic_to_error() {
    assert!(
        matches!(sibling_error(true).await, RuntimeError::Internal(message) if message.contains("embed task panicked") && message.contains("keyed provider panic fixture"))
    );
}

async fn vector_rollback(models: &[&str], namespace: &str) {
    let rt = rt();
    let tok = NamespaceToken::for_namespace(Namespace::parse(namespace).unwrap());
    for name in models {
        let (provider, _) = ConstVecProvider::new(name, 4);
        rt.register_embedder(provider);
    }
    let (_arm, expected) = if models.len() == 1 {
        (
            Some(crate::arm_vector_fail_scoped(namespace)),
            "injected vector failure",
        )
    } else {
        crate::arm_vector_fail_after(1);
        (None, "injected vector insert failure")
    };
    let error = create(&rt, &tok).await.unwrap_err();
    let message = error.to_string();
    assert!(
        message.contains("entity-finalizer-vector-insert failed in storage"),
        "{message}"
    );
    assert!(!message.contains(expected), "{message}");

    let mut tables: Vec<String> = [
        "entities",
        "entity_keys",
        "entity_aliases",
        "fts_entities",
        "fts_entities_rowids",
        "ann_write_log",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();
    tables.extend(
        models
            .iter()
            .map(|name| format!("vec_{}", crate::config::sanitize_key(name))),
    );
    let sql = rt.sql();
    let mut reader = sql.reader().await.unwrap();
    for table in tables {
        let count = reader
            .count(khive_storage::SqlStatement::new(
                format!("SELECT count(*) FROM {table}"),
                vec![],
            ))
            .await
            .unwrap();
        assert_eq!(count, 0, "partial keyed create in {table}");
    }
    drop(reader);

    let crate::KeyedEntityCreate::Created { entity, .. } = create(&rt, &tok).await.unwrap() else {
        panic!("the consumed fault should leave a free key");
    };
    let crate::KeyedEntityCreate::Replayed { entity: replay } = create(&rt, &tok).await.unwrap()
    else {
        panic!("retry must replay the committed holder");
    };
    assert_eq!(entity.id, replay.id);
    for name in models {
        let present = rt
            .vectors_for_model(&tok, name)
            .unwrap()
            .batch_exists(&[entity.id], namespace)
            .await
            .unwrap();
        assert!(present.contains(&entity.id), "missing vector for {name}");
    }
    let mut reader = sql.reader().await.unwrap();
    let log_count = reader
        .count(khive_storage::SqlStatement::new(
            "SELECT count(*) FROM ann_write_log WHERE subject_id = ?1 AND op = 'upsert'",
            vec![SqlValue::Text(entity.id.to_string())],
        ))
        .await
        .unwrap();
    assert_eq!(log_count, models.len() as u64);
}

#[tokio::test]
async fn keyed_create_rolls_back_single_vector_failure() {
    vector_rollback(&["keyed-vector-a"], "keyed-vector-one").await;
}

#[tokio::test]
async fn keyed_create_rolls_back_second_vector_failure() {
    vector_rollback(&["keyed-vector-a", "keyed-vector-b"], "keyed-vector-two").await;
}
