//! Transactional storage for complete passage generations (ADR-051).

use khive_runtime::{KhiveRuntime, RuntimeError};
use khive_score::vector::l2_normalize;
use khive_storage::types::{SqlRow, SqlStatement, SqlValue};
use khive_storage::{AtomicUnitOp, SqlWriter, StorageError, StorageResult};

use super::super::util::{new_id, sql_err};
use super::passage_render::SectionSource;

pub(super) struct PassageSource {
    pub(super) name: String,
    pub(super) content: String,
    pub(super) tags: String,
    pub(super) sections: Vec<SectionSource>,
}

pub(super) struct Ticket {
    generation: Generation,
    source: PassageSource,
}

impl Ticket {
    pub(super) fn source(&self) -> &PassageSource {
        &self.source
    }
}

pub(super) enum Begin {
    Ready(Box<Ticket>),
    AlreadyActive,
    Missing,
}

pub(super) struct EmbeddedPassage {
    pub(super) start_byte: usize,
    pub(super) end_byte: usize,
    pub(super) embedding: Vec<f32>,
}

#[derive(Clone)]
struct Generation {
    id: String,
    namespace: String,
    atom_id: String,
    model: String,
    fingerprint: String,
    source_bytes: i64,
}

impl Generation {
    fn params(&self) -> Vec<SqlValue> {
        vec![
            SqlValue::Text(self.id.clone()),
            SqlValue::Text(self.namespace.clone()),
            SqlValue::Text(self.atom_id.clone()),
            SqlValue::Text(self.model.clone()),
            SqlValue::Text(self.fingerprint.clone()),
            SqlValue::Integer(self.source_bytes),
        ]
    }

    fn parent(&self) -> Vec<SqlValue> {
        vec![
            SqlValue::Text(self.namespace.clone()),
            SqlValue::Text(self.atom_id.clone()),
        ]
    }

    async fn current(&self, writer: &mut dyn SqlWriter) -> StorageResult<bool> {
        Ok(writer
            .query_scalar(SqlStatement::new(
                khive_runtime::sql!("knowledge_passage_current"),
                self.params(),
            ))
            .await?
            .is_some())
    }
}

async fn atomic<T: Send + 'static>(
    runtime: &KhiveRuntime,
    operation: &'static str,
    op: AtomicUnitOp,
) -> Result<T, RuntimeError> {
    let result = runtime
        .sql()
        .atomic_unit(op)
        .await
        .map_err(|e| sql_err(operation, e))?;
    result
        .downcast::<T>()
        .map(|value| *value)
        .map_err(|_| RuntimeError::Internal(format!("invalid {operation} outcome")))
}

fn text(row: &SqlRow, field: &str) -> StorageResult<String> {
    row.text(field)
        .map(str::to_owned)
        .map_err(|err| StorageError::Internal(err.to_string()))
}

pub(super) async fn begin(
    runtime: &KhiveRuntime,
    namespace: &str,
    atom_id: &str,
    model: &str,
    force: bool,
    fingerprint: &str,
) -> Result<Begin, RuntimeError> {
    let namespace = namespace.to_owned();
    let atom_id = atom_id.to_owned();
    let model = model.to_owned();
    let fingerprint = fingerprint.to_owned();
    atomic(
        runtime,
        "begin passage generation",
        Box::new(move |writer| {
            Box::pin(async move {
                let parent = vec![
                    SqlValue::Text(namespace.clone()),
                    SqlValue::Text(atom_id.clone()),
                ];
                let mut recipe = parent.clone();
                recipe.extend([
                    SqlValue::Text(model.clone()),
                    SqlValue::Text(fingerprint.clone()),
                ]);
                writer
                    .execute(SqlStatement::new(
                        khive_runtime::sql!("knowledge_passage_discard_recipe"),
                        recipe.clone(),
                    ))
                    .await?;
                if !force
                    && writer
                        .query_scalar(SqlStatement::new(
                            khive_runtime::sql!("knowledge_passage_active"),
                            recipe,
                        ))
                        .await?
                        .is_some()
                {
                    return Ok(Box::new(Begin::AlreadyActive) as Box<dyn std::any::Any + Send>);
                }
                let Some(row) = writer
                    .query_row(SqlStatement::new(
                        khive_runtime::sql!("knowledge_passage_source"),
                        parent.clone(),
                    ))
                    .await?
                else {
                    return Ok(Box::new(Begin::Missing));
                };
                let rows = writer
                    .query_all(SqlStatement::new(
                        khive_runtime::sql!("knowledge_passage_boundaries"),
                        parent.clone(),
                    ))
                    .await?;
                let sections = rows
                    .iter()
                    .map(|row| {
                        Ok(SectionSource {
                            heading: text(row, "heading")?,
                            content: text(row, "content")?,
                        })
                    })
                    .collect::<StorageResult<Vec<_>>>()?;
                let source = PassageSource {
                    name: text(&row, "name")?,
                    content: text(&row, "content")?,
                    tags: text(&row, "tags")?,
                    sections,
                };
                let generation = Generation {
                    id: new_id(),
                    namespace,
                    atom_id,
                    model,
                    fingerprint,
                    source_bytes: i64::try_from(source.content.len()).map_err(|_| {
                        StorageError::Internal(
                            "passage source length exceeds SQLite INTEGER".into(),
                        )
                    })?,
                };
                writer
                    .execute(SqlStatement::new(
                        khive_runtime::sql!("knowledge_passage_discard_pending"),
                        parent,
                    ))
                    .await?;
                writer
                    .execute(SqlStatement::new(
                        khive_runtime::sql!("knowledge_passage_stage"),
                        generation.params(),
                    ))
                    .await?;
                Ok(Box::new(Begin::Ready(Box::new(Ticket {
                    generation,
                    source,
                }))))
            })
        }),
    )
    .await
}

fn encode_passages(
    ticket: &Ticket,
    dimensions: usize,
    passages: Vec<EmbeddedPassage>,
) -> StorageResult<Vec<SqlStatement>> {
    let content = &ticket.source.content;
    let mut next = 0;
    let mut inserts = Vec::with_capacity(passages.len());
    for (ordinal, mut passage) in passages.into_iter().enumerate() {
        if passage.start_byte != next
            || passage.end_byte <= next
            || !content.is_char_boundary(passage.end_byte)
        {
            return Err(StorageError::Internal(
                "invalid passage source ranges".into(),
            ));
        }
        if dimensions == 0
            || passage.embedding.len() != dimensions
            || !passage
                .embedding
                .iter()
                .map(|x| x * x)
                .sum::<f32>()
                .is_finite()
        {
            return Err(StorageError::Internal("invalid passage embedding".into()));
        }
        l2_normalize(&mut passage.embedding);
        inserts.push(SqlStatement::new(
            khive_runtime::sql!("knowledge_passage_insert"),
            vec![
                SqlValue::Text(ticket.generation.id.clone()),
                SqlValue::Integer(ordinal as i64),
                SqlValue::Integer(next as i64),
                SqlValue::Integer(passage.end_byte as i64),
                SqlValue::Blob(khive_storage::encode_f32_le(&passage.embedding)),
            ],
        ));
        next = passage.end_byte;
    }
    if inserts.is_empty() || next != content.len() {
        return Err(StorageError::Internal(
            "incomplete passage source coverage".into(),
        ));
    }
    Ok(inserts)
}

pub(super) async fn publish(
    runtime: &KhiveRuntime,
    ticket: &Ticket,
    current_model: &str,
    current_fingerprint: &str,
    dimensions: usize,
    passages: Vec<EmbeddedPassage>,
) -> Result<bool, RuntimeError> {
    let generation = ticket.generation.clone();
    if generation.model != current_model || generation.fingerprint != current_fingerprint {
        return Ok(false);
    }
    // Prepare blobs outside the writer. An obsolete completion is harmless even if
    // its work was incomplete, so surface validation errors only for a current ticket.
    let inserts = encode_passages(ticket, dimensions, passages);
    atomic(
        runtime,
        "publish passage generation",
        Box::new(move |writer| {
            Box::pin(async move {
                if !generation.current(writer).await? {
                    return Ok(Box::new(false) as Box<dyn std::any::Any + Send>);
                }
                for insert in inserts? {
                    if writer.execute(insert).await? != 1 {
                        return Err(StorageError::Internal(
                            "passage insert did not store one vector".into(),
                        ));
                    }
                }
                writer
                    .execute(SqlStatement::new(
                        khive_runtime::sql!("knowledge_passage_discard_active"),
                        generation.parent(),
                    ))
                    .await?;
                let activated = writer
                    .execute(SqlStatement::new(
                        khive_runtime::sql!("knowledge_passage_activate"),
                        generation.params(),
                    ))
                    .await?;
                if activated != 1 {
                    return Err(StorageError::Internal(
                        "passage generation activation lost its ticket".into(),
                    ));
                }
                Ok(Box::new(true))
            })
        }),
    )
    .await
}

pub(super) async fn abandon(runtime: &KhiveRuntime, ticket: &Ticket) -> Result<bool, RuntimeError> {
    let statement = SqlStatement::new(
        khive_runtime::sql!("knowledge_passage_abandon"),
        ticket.generation.params(),
    );
    let mut writer = runtime
        .sql()
        .writer()
        .await
        .map_err(|e| sql_err("abandon passage generation", e))?;
    writer
        .execute(statement)
        .await
        .map(|count| count != 0)
        .map_err(|e| sql_err("abandon passage generation", e))
}

pub(super) async fn withdraw(
    runtime: &KhiveRuntime,
    ticket: &Ticket,
) -> Result<bool, RuntimeError> {
    let generation = ticket.generation.clone();
    atomic(
        runtime,
        "withdraw passage generation",
        Box::new(move |writer| {
            Box::pin(async move {
                if !generation.current(writer).await? {
                    return Ok(Box::new(false) as Box<dyn std::any::Any + Send>);
                }
                writer
                    .execute(SqlStatement::new(
                        khive_runtime::sql!("knowledge_passage_withdraw"),
                        generation.parent(),
                    ))
                    .await?;
                Ok(Box::new(true))
            })
        }),
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn passage(start_byte: usize, end_byte: usize, embedding: &[f32]) -> EmbeddedPassage {
        EmbeddedPassage {
            start_byte,
            end_byte,
            embedding: embedding.to_vec(),
        }
    }

    #[test]
    fn passage_storage_requires_complete_utf8_ranges_and_vectors_in_one_space() {
        let ticket = Ticket {
            generation: Generation {
                id: "generation".into(),
                namespace: "research".into(),
                atom_id: "atom".into(),
                model: "example".into(),
                fingerprint: "recipe".into(),
                source_bytes: 4,
            },
            source: PassageSource {
                name: "sample".into(),
                content: "éab".into(),
                tags: "[]".into(),
                sections: vec![],
            },
        };
        let good = passage(0, 2, &[3.0, 4.0]);
        let inserts = encode_passages(&ticket, 2, vec![good, passage(2, 4, &[0.0, 1.0])]).unwrap();
        assert_eq!(inserts.len(), 2);
        for (i, statement) in inserts.iter().enumerate() {
            let [SqlValue::Text(generation), SqlValue::Integer(ordinal), SqlValue::Integer(start), SqlValue::Integer(end), SqlValue::Blob(bytes)] =
                statement.params.as_slice()
            else {
                panic!("unexpected passage insert");
            };
            assert_eq!(generation, "generation");
            assert_eq!(
                (*ordinal, *start, *end),
                (i as i64, 2 * i as i64, 2 * i as i64 + 2)
            );
            let vector = if i == 0 { [0.6, 0.8] } else { [0.0, 1.0] };
            assert_eq!(bytes, &khive_storage::encode_f32_le(&vector));
        }
        let v = &[0.0, 1.0];
        for rows in [
            vec![],
            vec![passage(1, 4, v)],
            vec![passage(0, 2, v)],
            vec![passage(0, 1, v), passage(1, 4, v)],
            vec![passage(0, 5, v)],
            vec![passage(0, 2, v), passage(3, 4, v)],
            vec![passage(0, 3, v), passage(2, 4, v)],
            vec![passage(0, 0, v), passage(0, 4, v)],
            vec![passage(0, 4, &[1.0])],
            vec![passage(0, 4, &[f32::NAN, 1.0])],
            vec![passage(0, 4, &[f32::INFINITY, 1.0])],
        ] {
            assert!(encode_passages(&ticket, 2, rows).is_err());
        }
        assert!(encode_passages(&ticket, 0, vec![passage(0, 4, &[])]).is_err());
    }
}
