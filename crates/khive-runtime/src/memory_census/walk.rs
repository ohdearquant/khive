use khive_db::memory_census as sql;
use khive_storage::{SqlReader, SqlRow, SqlStatement, SqlValue};
use uuid::Uuid;

use super::state::{reference_range, Active, Source, State};
use super::{
    CensusNamespace, MemoryCensusError, MemoryCensusFinding, MemoryCensusPage, MemoryCensusScope,
};

type Result<T> = std::result::Result<T, MemoryCensusError>;

struct Budget {
    remaining: usize,
    spent: usize,
}
impl Budget {
    fn charge(&mut self, count: usize) {
        // All statements are bounded BEFORE execution by the remaining budget.
        assert!(count <= self.remaining);
        self.remaining -= count;
        self.spent += count;
    }
}

fn uuid(row: &SqlRow, column: &str) -> Result<Uuid> {
    row.text(column)
        .ok()
        .and_then(|text| text.parse().ok())
        .ok_or(MemoryCensusError::MalformedRow)
}

fn text(row: &SqlRow, column: &str) -> Result<String> {
    row.text(column)
        .map(str::to_owned)
        .map_err(|_| MemoryCensusError::MalformedRow)
}

fn carrier(row: &SqlRow) -> Result<Source> {
    let reference = row
        .opt_text("stored_value")
        .map_err(|_| MemoryCensusError::MalformedRow)?;
    Ok(Source::Carrier {
        id: uuid(row, "id")?,
        version: row
            .i64("version")
            .map_err(|_| MemoryCensusError::MalformedRow)?,
        reference: reference
            .filter(|value| value.len() <= 45 && reference_range(value).is_some())
            .map(str::to_owned),
    })
}

impl MemoryCensusScope<'_> {
    pub(super) async fn read_page(
        &self,
        after: Option<&str>,
        limit: usize,
    ) -> Result<MemoryCensusPage> {
        let mut state = match after {
            Some(encoded) => self.open_state(encoded)?,
            None => State::new(self.namespaces.len()),
        };
        let mut budget = Budget {
            remaining: limit,
            spent: 0,
        };
        let mut findings = Vec::new();
        if self.namespaces.is_empty() {
            return Ok(MemoryCensusPage {
                findings,
                examined: 0,
                next: None,
            });
        }
        let mut reader = self.runtime.sql().reader().await?;
        loop {
            if budget.remaining == 0 {
                break;
            }
            if let Some(active) = state.active.take() {
                match active {
                    Active::Prefix {
                        partition,
                        id,
                        version,
                        reference,
                        after,
                    } => {
                        // Revalidate both on first use of a prefetched carrier and
                        // on EVERY resumed prefix, before touching its hidden offset.
                        self.recheck(
                            reader.as_mut(),
                            &mut budget,
                            partition,
                            id,
                            version,
                            &reference,
                        )
                        .await?;
                        if budget.remaining == 0 {
                            state.active = Some(Active::Prefix {
                                partition,
                                id,
                                version,
                                reference,
                                after,
                            });
                            break;
                        }
                        let (start, end) = reference_range(&reference)
                            .ok_or(MemoryCensusError::CursorUnavailable)?;
                        let count = budget.remaining as u32;
                        let rows = reader
                            .query_all(sql::target_page(&start, &end, after, count))
                            .await?;
                        budget.charge(rows.len().max(1));
                        let namespace = &self.namespaces[partition / 2];
                        let mut last = after;
                        for row in &rows {
                            last = Some(uuid(row, "id")?);
                            let target = row
                                .text("namespace")
                                .map_err(|_| MemoryCensusError::MalformedRow)?;
                            if target != namespace && target != "local" {
                                findings.push(MemoryCensusFinding::Property {
                                    carrier_id: id,
                                    carrier_namespace: namespace.clone(),
                                    stored_value: reference.clone(),
                                    target_namespace: self.screen(target),
                                });
                            }
                        }
                        if rows.len() == count as usize {
                            state.active = Some(Active::Prefix {
                                partition,
                                id,
                                version,
                                reference,
                                after: last,
                            });
                            break;
                        }
                    }
                    Active::Edge { partition, source } => {
                        if budget.remaining < 4 {
                            state.active = Some(Active::Edge { partition, source });
                            break;
                        }
                        self.edge(
                            reader.as_mut(),
                            &mut budget,
                            partition,
                            source,
                            &mut findings,
                        )
                        .await?;
                    }
                }
                continue;
            }
            // One paid lookahead per namespace/population. Persist every head
            // inside the envelope; unequal partitions cannot skip a lower ID.
            for (index, part) in state.partitions.iter_mut().enumerate() {
                if part.done || part.head.is_some() {
                    continue;
                }
                if budget.remaining == 0 {
                    break;
                }
                let namespace = &self.namespaces[index / 2];
                let statement = if index.is_multiple_of(2) {
                    sql::carrier_page(namespace, part.after, 1)
                } else {
                    sql::edge_page(namespace, part.after, 1)
                };
                budget.charge(1);
                let row = reader.query_row(statement).await?;
                part.head = row
                    .as_ref()
                    .map(|row| {
                        if index.is_multiple_of(2) {
                            carrier(row)
                        } else {
                            Ok(Source::Edge {
                                id: uuid(row, "id")?,
                                source: uuid(row, "source_id")?,
                                target: uuid(row, "target_id")?,
                                remote: row
                                    .opt_text("target_backend")
                                    .map_err(|_| MemoryCensusError::MalformedRow)?
                                    .is_some(),
                            })
                        }
                    })
                    .transpose()?;
                part.done = part.head.is_none();
            }
            if state
                .partitions
                .iter()
                .any(|part| !part.done && part.head.is_none())
            {
                break;
            }
            let next = state
                .partitions
                .iter()
                .enumerate()
                .filter_map(|(index, part)| part.head.as_ref().map(|head| (head.id(), index)))
                .min();
            let Some((id, index)) = next else {
                break;
            };
            let part = &mut state.partitions[index];
            let source = part
                .head
                .take()
                .ok_or(MemoryCensusError::CursorUnavailable)?;
            part.after = Some(id);
            state.active = match source {
                Source::Carrier {
                    id,
                    version,
                    reference: Some(reference),
                } => Some(Active::Prefix {
                    partition: index,
                    id,
                    version,
                    reference,
                    after: None,
                }),
                Source::Carrier {
                    reference: None, ..
                } => None,
                source @ Source::Edge { .. } => Some(Active::Edge {
                    partition: index,
                    source,
                }),
            };
        }
        let complete = state.active.is_none() && state.partitions.iter().all(|part| part.done);
        Ok(MemoryCensusPage {
            findings,
            examined: budget.spent,
            next: if complete {
                None
            } else {
                Some(self.seal_state(&state)?)
            },
        })
    }

    async fn recheck(
        &self,
        reader: &mut dyn SqlReader,
        budget: &mut Budget,
        partition: usize,
        id: Uuid,
        version: i64,
        reference: &str,
    ) -> Result<()> {
        let namespace = self
            .namespaces
            .get(partition / 2)
            .ok_or(MemoryCensusError::CursorUnavailable)?;
        budget.charge(1);
        let row = reader
            .query_row(sql::carrier(id, namespace))
            .await?
            .ok_or(MemoryCensusError::CarrierChanged)?;
        if row
            .i64("version")
            .map_err(|_| MemoryCensusError::MalformedRow)?
            != version
            || row
                .opt_text("stored_value")
                .map_err(|_| MemoryCensusError::MalformedRow)?
                != Some(reference)
        {
            return Err(MemoryCensusError::CarrierChanged);
        }
        Ok(())
    }

    async fn edge(
        &self,
        reader: &mut dyn SqlReader,
        budget: &mut Budget,
        partition: usize,
        source: Source,
        findings: &mut Vec<MemoryCensusFinding>,
    ) -> Result<()> {
        let Source::Edge {
            id,
            source,
            target,
            remote,
        } = source
        else {
            return Err(MemoryCensusError::CursorUnavailable);
        };
        let namespace = &self.namespaces[partition / 2];
        budget.charge(1);
        let current = reader
            .query_row(
                SqlStatement::new(
                    include_str!("../../sql/memory-census-edge-recheck.sql"),
                    vec![
                        SqlValue::Text(id.to_string()),
                        SqlValue::Text(namespace.clone()),
                    ],
                )
                .labelled("memory-census-edge-recheck"),
            )
            .await?
            .ok_or(MemoryCensusError::EdgeChanged)?;
        if uuid(&current, "source_id")? != source
            || uuid(&current, "target_id")? != target
            || current
                .opt_text("target_backend")
                .map_err(|_| MemoryCensusError::MalformedRow)?
                .is_some()
                != remote
        {
            return Err(MemoryCensusError::EdgeChanged);
        }
        if remote {
            findings.push(MemoryCensusFinding::RemoteTarget {
                edge_id: id,
                edge_namespace: namespace.clone(),
            });
            return Ok(());
        }
        let (start, end) =
            reference_range(&target.to_string()).ok_or(MemoryCensusError::MalformedRow)?;
        budget.charge(1);
        let Some(row) = reader
            .query_row(sql::target_page(&start, &end, None, 1))
            .await?
        else {
            // A present non-memory primary target is outside this census. A
            // genuinely absent local target has separate source-only evidence.
            if Self::endpoint_namespace(reader, budget, target)
                .await?
                .is_none()
            {
                findings.push(MemoryCensusFinding::LocalDangling {
                    edge_id: id,
                    edge_namespace: namespace.clone(),
                });
            }
            return Ok(());
        };
        let target_namespace = text(&row, "namespace")?;
        if target_namespace == *namespace || target_namespace == "local" {
            return Ok(());
        }
        let source_namespace = Self::endpoint_namespace(reader, budget, source)
            .await?
            .map(|namespace| self.screen(&namespace))
            .unwrap_or(CensusNamespace::Unreadable);
        findings.push(MemoryCensusFinding::Edge {
            edge_id: id,
            edge_namespace: namespace.clone(),
            source_namespace,
            target_namespace: self.screen(&target_namespace),
        });
        Ok(())
    }

    async fn endpoint_namespace(
        reader: &mut dyn SqlReader,
        budget: &mut Budget,
        id: Uuid,
    ) -> Result<Option<String>> {
        // Primary entity-before-note precedence, without lazy store factories or
        // loading endpoint content. Tombstones remain evidence, as with targets.
        for (statement, label) in [
            (
                include_str!("../../sql/memory-census-source-entity.sql"),
                "memory-census-source-entity",
            ),
            (
                include_str!("../../sql/memory-census-source-note.sql"),
                "memory-census-source-note",
            ),
        ] {
            budget.charge(1);
            if let Some(row) = reader
                .query_row(
                    SqlStatement::new(statement, vec![SqlValue::Text(id.to_string())])
                        .labelled(label),
                )
                .await?
            {
                return Ok(Some(text(&row, "namespace")?));
            }
        }
        Ok(None)
    }
}
