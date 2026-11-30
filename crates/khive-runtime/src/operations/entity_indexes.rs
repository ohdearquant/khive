//! Required synchronous index effects for entity write plans.

use super::*;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum EntityIndexEmbeddings {
    Deferred,
    Sequential,
    Concurrent,
}

impl KhiveRuntime {
    /// Prepare required index effects before an entity write takes its writer.
    /// Bulk and direct structural ingest deliberately defer dense vectors.
    pub(crate) async fn prepare_admitted_entity_indexes(
        &self,
        token: &NamespaceToken,
        entity: &Entity,
        attachments: &[Attachment],
        embed: bool,
    ) -> RuntimeResult<(
        Vec<PlanStatement>,
        crate::retrieval::EmbeddingTruncationReport,
    )> {
        let embeddings = if embed {
            EntityIndexEmbeddings::Sequential
        } else {
            EntityIndexEmbeddings::Deferred
        };
        self.prepare_entity_indexes(token, entity, attachments, embeddings)
            .await
    }

    pub(super) async fn prepare_entity_indexes(
        &self,
        token: &NamespaceToken,
        entity: &Entity,
        attachments: &[Attachment],
        embeddings: EntityIndexEmbeddings,
    ) -> RuntimeResult<(
        Vec<PlanStatement>,
        crate::retrieval::EmbeddingTruncationReport,
    )> {
        let _ = self.entities(token)?;
        let _ = self.text(token)?;
        let document = entity_fts_document(entity);
        let mut statements = vec![PlanStatement {
            statement: khive_db::stores::text::delete_document_statement(
                "fts_entities",
                &entity.namespace,
                entity.id,
            ),
            guard: None,
        }];
        statements.extend(
            insert_document_statements("fts_entities", &document)
                .into_iter()
                .map(|statement| PlanStatement {
                    statement,
                    guard: Some(AffectedRowGuard::exactly(1)),
                }),
        );
        for attachment in attachments {
            statements.push(PlanStatement {
                statement: khive_db::stores::attachment::attachment_upsert_statement(attachment)?,
                guard: Some(AffectedRowGuard::exactly(1)),
            });
        }
        let mut report = crate::retrieval::EmbeddingTruncationReport::default();
        if embeddings == EntityIndexEmbeddings::Deferred {
            return Ok((statements, report));
        }

        let models = self.registered_embedding_model_names();
        let model_metadata = models
            .iter()
            .map(|name| {
                self.vector_model_metadata(name).map(|(name, dimensions)| {
                    let table_key = crate::config::sanitize_key(&name);
                    (table_key, name, dimensions)
                })
            })
            .collect::<RuntimeResult<Vec<_>>>()?;
        let model_specs: Vec<_> = model_metadata
            .iter()
            .map(|(key, _, dimensions)| (key.as_str(), *dimensions))
            .collect();
        if !model_specs.is_empty() {
            self.backend().ensure_vector_tables(&model_specs)?;
        }
        let mut concurrent = if embeddings == EntityIndexEmbeddings::Concurrent && models.len() > 1
        {
            Some(
                self.embed_entity_models(token, &models, &document.body)
                    .await?
                    .into_iter(),
            )
        } else {
            None
        };
        for (model, (table_key, stored_model, dimensions)) in models.iter().zip(&model_metadata) {
            let outcome = match &mut concurrent {
                Some(outcomes) => outcomes.next().expect("one embedding per registered model"),
                None => {
                    self.embed_document_with_model_outcome_for_token(token, model, &document.body)
                        .await?
                }
            };
            if outcome.vector.len() != *dimensions {
                return Err(RuntimeError::InvalidInput(format!(
                    "entity embedding dimension mismatch for model {model}"
                )));
            }
            if outcome.vector.iter().any(|value| !value.is_finite()) {
                return Err(RuntimeError::InvalidInput(
                    "entity embedding contains a non-finite value".into(),
                ));
            }
            report.observe(&outcome);
            statements.extend(
                crate::atomic_message::vector_insert_statements_for_substrate(
                    &format!("vec_{table_key}"),
                    &entity.namespace,
                    entity.id,
                    SubstrateKind::Entity,
                    "entity.body",
                    stored_model,
                    &outcome.vector,
                    "entity-finalizer-vector",
                    Some(AffectedRowGuard::exactly(1)),
                ),
            );
        }
        Ok((statements, report))
    }

    /// Gather every model in registration order, returning the first provider or
    /// task error without waiting for a slower sibling. Writes stay in the caller.
    pub(super) async fn embed_entity_models(
        &self,
        token: &NamespaceToken,
        models: &[String],
        body: &str,
    ) -> RuntimeResult<Vec<crate::retrieval::DocumentEmbeddingOutcome>> {
        let usage = crate::usage::current();
        let mut tasks = tokio::task::JoinSet::new();
        for (index, model) in models.iter().enumerate() {
            let rt = self.clone();
            let token = token.clone();
            let name = model.clone();
            let text = body.to_owned();
            let usage = usage.clone();
            tasks.spawn(crate::runtime::inherit_request_embedder_scope(async move {
                let embedding =
                    rt.embed_document_with_model_outcome_for_token(&token, &name, &text);
                let result = match usage {
                    Some(usage) => crate::usage::scope(usage, embedding).await,
                    None => embedding.await,
                };
                (index, result)
            }));
        }
        drain_embed_join_set(tasks, models.len()).await
    }
}
