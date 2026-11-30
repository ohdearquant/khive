//! Reindex private passage generations without changing the retrieval path.

use khive_runtime::retrieval::DocumentEmbeddingWindow;
use khive_storage::types::{SqlStatement, SqlValue};

use super::passage_render::render_passages;
use super::passage_store::{self, Begin, EmbeddedPassage};
use super::{row_str, sql_err, KhiveRuntime, NamespaceToken, RuntimeError};
use crate::knowledge::util::atom_embed_text_fields;

const PASSAGE_RECIPE: &str = "knowledge-passages-v1";

/// Atom coverage observed during the private companion pass.
#[derive(Debug, Default, serde::Deserialize, serde::Serialize)]
pub struct KnowledgePassageReindexReport {
    pub supported: bool,
    pub complete: u64,
    pub ordinary: u64,
    pub pending: u64,
    pub failed: u64,
}

#[derive(PartialEq, Eq)]
enum Fit {
    Ordinary,
    Long,
    Unverified,
}

async fn ordinary_fit(
    engine: &DocumentEmbeddingWindow,
    name: &str,
    content: &str,
    tags: &str,
) -> Result<Fit, RuntimeError> {
    let text = atom_embed_text_fields(name, content, tags);
    if text.trim().is_empty() {
        return Ok(Fit::Ordinary);
    }
    if text.len() > engine.byte_limit() {
        return Ok(Fit::Long);
    }
    Ok(match engine.count_tokens(text).await? {
        Some(tokens) if tokens <= engine.token_limit() => Fit::Ordinary,
        Some(_) => Fit::Long,
        None => Fit::Unverified,
    })
}

struct Candidate {
    id: String,
    name: String,
    content: String,
    tags: String,
    has_generation: bool,
    already_covered: bool,
}

#[derive(Clone, Copy)]
enum Coverage {
    Complete,
    Ordinary,
    Pending,
}

struct IndexPass<'a> {
    runtime: &'a KhiveRuntime,
    engine: &'a DocumentEmbeddingWindow,
    namespace: &'a str,
    fingerprint: String,
    force: bool,
    batch_size: usize,
}

impl IndexPass<'_> {
    async fn index_atom(&self, atom: &Candidate) -> Result<Coverage, RuntimeError> {
        if atom.already_covered && !self.force {
            return Ok(Coverage::Complete);
        }
        let fit = ordinary_fit(self.engine, &atom.name, &atom.content, &atom.tags).await?;
        if fit == Fit::Ordinary && !atom.has_generation {
            return Ok(Coverage::Ordinary);
        }
        if fit == Fit::Unverified {
            return Ok(Coverage::Pending);
        }

        let ticket = match passage_store::begin(
            self.runtime,
            self.namespace,
            &atom.id,
            self.engine.model_name(),
            self.force,
            &self.fingerprint,
        )
        .await?
        {
            Begin::Ready(ticket) => ticket,
            Begin::AlreadyActive => return Ok(Coverage::Complete),
            Begin::Missing => return Ok(Coverage::Pending),
        };
        let result = self.finish_atom(atom, fit, &ticket).await;
        if matches!(&result, Ok(Coverage::Pending) | Err(_)) {
            passage_store::abandon(self.runtime, &ticket).await?;
        }
        result
    }

    async fn finish_atom(
        &self,
        atom: &Candidate,
        mut fit: Fit,
        ticket: &passage_store::Ticket,
    ) -> Result<Coverage, RuntimeError> {
        let source = ticket.source();
        if source.name != atom.name || source.content != atom.content || source.tags != atom.tags {
            fit = ordinary_fit(self.engine, &source.name, &source.content, &source.tags).await?;
        }
        match fit {
            Fit::Ordinary => {
                return Ok(if passage_store::withdraw(self.runtime, ticket).await? {
                    Coverage::Ordinary
                } else {
                    Coverage::Pending
                });
            }
            Fit::Unverified => return Ok(Coverage::Pending),
            Fit::Long => {}
        }

        let ranges = render_passages(
            &source.content,
            &source.name,
            &source.sections,
            self.engine.byte_limit(),
            self.engine.token_limit(),
            |text| self.engine.count_tokens(text),
        )
        .await?;
        let Some(ranges) = ranges else {
            return Ok(Coverage::Pending);
        };

        let mut passages = Vec::with_capacity(ranges.len());
        for batch in ranges.chunks(self.batch_size) {
            let texts: Vec<_> = batch.iter().map(|passage| passage.text.clone()).collect();
            let Some(vectors) = self.engine.embed_complete(&texts).await? else {
                return Ok(Coverage::Pending);
            };
            for (passage, vector) in batch.iter().zip(vectors) {
                passages.push(EmbeddedPassage {
                    start_byte: passage.start,
                    end_byte: passage.end,
                    embedding: vector,
                });
            }
        }

        Ok(
            if passage_store::publish(
                self.runtime,
                ticket,
                self.engine.model_name(),
                &self.fingerprint,
                self.engine.dimensions(),
                passages,
            )
            .await?
            {
                Coverage::Complete
            } else {
                Coverage::Pending
            },
        )
    }
}

pub(crate) async fn embed_passages(
    runtime: &KhiveRuntime,
    token: &NamespaceToken,
    force: bool,
    batch_size: usize,
) -> Result<KnowledgePassageReindexReport, RuntimeError> {
    let mut report = KnowledgePassageReindexReport::default();
    let Some(engine) = runtime.default_document_embedding_window(token).await? else {
        return Ok(report);
    };
    report.supported = true;
    let pass = IndexPass {
        runtime,
        engine: &engine,
        namespace: token.namespace().as_str(),
        fingerprint: engine.fingerprint(PASSAGE_RECIPE).to_string(),
        force,
        batch_size: batch_size.clamp(1, 256),
    };
    let mut cursor = String::new();
    let sql = runtime.sql();
    loop {
        // Page only this namespace. No writer connection stays held during tokenizer
        // calls, and ordinary atoms without passage state do not need a writer.
        let rows = async {
            let mut reader = sql
                .reader()
                .await
                .map_err(|error| sql_err("passage reindex reader", error))?;
            reader
                .query_all(SqlStatement::new(
                    khive_runtime::sql!("knowledge_passage_reindex_page"),
                    vec![
                        SqlValue::Text(pass.namespace.to_owned()),
                        SqlValue::Text(cursor.clone()),
                        SqlValue::Text(engine.model_name().into()),
                        SqlValue::Text(pass.fingerprint.clone()),
                        SqlValue::Integer(pass.batch_size.min(32) as i64),
                    ],
                ))
                .await
                .map_err(|error| sql_err("passage reindex page", error))
        }
        .await;
        let rows = match rows {
            Ok(rows) => rows,
            Err(error) => {
                report.failed += 1;
                tracing::warn!(%error, "private knowledge passage scan stopped");
                break;
            }
        };
        if rows.is_empty() {
            break;
        }

        for row in rows {
            let Some(id) = row_str(&row, "id") else {
                report.failed += 1;
                tracing::warn!("passage reindex row is missing the atom ID");
                return Ok(report);
            };
            let candidate = Candidate {
                id,
                name: row_str(&row, "name").unwrap_or_default(),
                content: row_str(&row, "content").unwrap_or_default(),
                tags: row_str(&row, "tags").unwrap_or_default(),
                has_generation: matches!(row.get("has_generation"), Some(SqlValue::Integer(1))),
                already_covered: matches!(row.get("already_covered"), Some(SqlValue::Integer(1))),
            };
            cursor.clone_from(&candidate.id);
            match pass.index_atom(&candidate).await {
                Ok(Coverage::Complete) => report.complete += 1,
                Ok(Coverage::Ordinary) => report.ordinary += 1,
                Ok(Coverage::Pending) => report.pending += 1,
                Err(error) => {
                    report.failed += 1;
                    tracing::warn!(atom_id = %candidate.id, %error, "knowledge passage reindex failed");
                }
            }
        }
    }
    Ok(report)
}
