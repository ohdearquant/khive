//! `operation.replay` (ADR-222 sections 10 and 12, Amendment 38): a version of a type read over
//! a list of operations, the label at each moment compared with what the frontier owed then. It
//! writes one scoreboard row to the namespace the call writes, which publishes the type, and
//! returns it; it reads the operations in the namespaces the call reads.

use serde_json::json;

use super::conforming::{
    call_limit, departures, pins, population, record_limit, Budget, Reading, Tally, Version,
    CALL_RECORD_BUDGET, RECORD_LIMIT_READ,
};
use super::{
    boxed, document_types_sought, evaluate, format_time, forms_named, missing_sought, now_us,
    read_requiring, stmt, text, unit_value, Applied, AtomicUnitOp, GroupBy, Loaded, NamespaceToken,
    OperationPack, OperationSelection, Params, Payload, Places, RuntimeError, SqlValue, Target,
    Value, VerbRegistry,
};
use crate::definition::{canonical_json, digest};
use crate::replay::{check_label_unread, label_results, LabelTally, Owed};

impl OperationPack {
    pub(super) async fn replay(
        &self,
        params: Params,
        registry: &VerbRegistry,
        token: &NamespaceToken,
    ) -> Result<Value, RuntimeError> {
        self.replay_within(params, registry, token, CALL_RECORD_BUDGET)
            .await
    }

    /// `replay` reading at most `limit` records and the one read that crosses it (A41.1): an
    /// operation's read is charged whatever the operation comes to, and a measured operation's
    /// moments' prefixes beside it; the operations are read in the order of their ids, and the
    /// first that would take the call past `limit` is counted under `call_limit`, as is every one
    /// after it (A41.2).
    pub(super) async fn replay_within(
        &self,
        params: Params,
        registry: &VerbRegistry,
        token: &NamespaceToken,
        limit: usize,
    ) -> Result<Value, RuntimeError> {
        let ids = population(&params)?;
        let type_id = params.str("type")?;
        let number = params
            .opt_i64("version")?
            .ok_or_else(|| params.invalid("version is required"))?;
        let label = params.str("label")?;
        // The type is the one the namespace the call writes publishes (section 10).
        let namespace = token.namespace().as_str().to_owned();
        let published = self
            .published_type(&params, &type_id, number, Some(&namespace), token)
            .await?;
        let results = label_results(&published.definition, &label)
            .map_err(|refusal| params.refused(refusal))?;
        check_label_unread(&published.definition, &label, &results)
            .map_err(|refusal| params.refused(refusal))?;
        // Every id is read before anything is measured, so an id the call cannot read refuses the
        // call and nothing is written (A38.5). The operations are read across the call's read
        // set: the namespace it writes holds the type, and an operation never lives there.
        let mut targets = Vec::with_capacity(ids.len());
        for id in &ids {
            targets.push(
                self.load_target_with_scope(id, token, OperationSelection::ReadSet)
                    .await?,
            );
        }
        let definition_digest = published.digest.clone();
        let read = json!({
            "namespace": published.namespace,
            "id": type_id,
            "version": number,
            "digest": published.digest,
        });
        let version = Version {
            read: read.clone(),
            definition: published.definition,
            step_types: published.step_types.into_iter().collect(),
        };
        // The forms reads take the namespace that publishes the version and its definition, as
        // the frontier of an operation pinning it takes them; one load serves every operation.
        let loaded = Loaded {
            operation_id: String::new(),
            namespace: published.namespace.clone(),
            opened_by: String::new(),
            opened_at_us: 0,
            recorded_at_us: None,
            parent: None,
            type_namespace: published.namespace,
            type_digest: definition_digest.clone(),
            definition: version.definition.clone(),
            step_types: version.step_types.clone(),
            typed_by: None,
        };

        targets.sort_by(|left, right| left.operation_id().cmp(right.operation_id()));
        let mut tally = Tally::default();
        let mut labels = LabelTally::default();
        let mut budget = Budget::new(limit);
        let mut highest: Vec<(String, i64)> = Vec::with_capacity(targets.len());
        for target in &targets {
            let operation_id = target.operation_id();
            if budget.is_cut() {
                // Left out by the cut, the operation enters the digest with its highest sequence
                // read alone; none of its records is counted (A41.3).
                highest.push((
                    operation_id.to_owned(),
                    self.highest_sequence(operation_id).await?,
                ));
                tally.skip(call_limit(limit));
                continue;
            }
            let own = match target {
                Target::Typed(typed) => Some(typed.type_view()),
                Target::Untyped { .. } => None,
            };
            let pinned = pins(own.as_ref(), &version.read);
            let (applied, read_highest) = self.version_read(target, &version, pinned).await?;
            highest.push((operation_id.to_owned(), read_highest));
            if !budget.spend(applied.as_ref().map_or(RECORD_LIMIT_READ, Vec::len)) {
                tally.skip(call_limit(limit));
                continue;
            }
            let Some(applied) = applied else {
                tally.skip(record_limit());
                continue;
            };
            let found = match departures(&params, &version, &applied, pinned)? {
                Reading::Departures(found) => found,
                skipped @ Reading::NotMeasured { .. } => {
                    tally.skip(skipped);
                    continue;
                }
            };
            // The moments' prefixes are read only when they fit what is left; an operation whose
            // prefixes do not is not measured, and the call is cut.
            let moments = Moments::of(&applied, &label);
            if !budget.spend(moments.prefix_records()) {
                tally.skip(call_limit(limit));
                continue;
            }
            tally.add(&found);
            self.read_moments(
                &params,
                registry,
                token,
                &loaded,
                target,
                &applied,
                &moments,
                pinned,
                &mut labels,
            )
            .await?;
        }

        let mut counts = tally.reply(Value::Null, targets.len());
        if let Value::Object(map) = &mut counts {
            map.remove("type");
            if let Some(kinds) = map.remove("counts") {
                map.insert("departures".to_owned(), kinds);
            }
            map.insert("label".to_owned(), labels.counts());
        }
        highest.sort();
        let population_digest = super::proposing::digest_of(&json!(highest))?;
        let counts_text = canonical_json(&counts)
            .map_err(|error| RuntimeError::Internal(format!("canonical form: {error}")))?;
        let counts_digest = digest(counts_text.as_bytes());
        let scoreboard_id = uuid::Uuid::now_v7().to_string();
        let recorded_by = token.actor().id.clone();
        let observed_us = now_us();
        let verb = params.verb.clone();
        let row = vec![
            text(&scoreboard_id),
            text(&namespace),
            text(&type_id),
            SqlValue::Integer(number),
            text(&definition_digest),
            text(&label),
            text(&population_digest),
            text(&counts_text),
            text(&counts_digest),
            SqlValue::Integer(observed_us),
            text(&recorded_by),
        ];
        let op: AtomicUnitOp = Box::new(move |writer| {
            Box::pin(async move {
                writer
                    .execute(stmt(include_str!("../sql/scoreboard-insert.sql"), row))
                    .await?;
                Ok(boxed(Value::Null))
            })
        });
        let out = self.runtime.sql().atomic_unit(op).await?;
        unit_value(out, &verb)?;
        Ok(json!({
            "scoreboard": {
                "id": scoreboard_id,
                "namespace": namespace,
                "type": read,
                "label": label,
                "population_digest": population_digest,
                "counts": counts,
                "counts_digest": counts_digest,
                "observed_at": format_time(observed_us),
                "recorded_by": recorded_by,
            }
        }))
    }

    /// Each moment of one operation (A38.1) compared with the frontier of the version `loaded`
    /// holds as of its time (A38.2), counted in `labels`. `applied` are the records
    /// `version_records` read of the operation against that version.
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn label_moments(
        &self,
        params: &Params,
        registry: &VerbRegistry,
        token: &NamespaceToken,
        loaded: &Loaded,
        target: &Target,
        applied: &[Applied],
        pinned: bool,
        label: &str,
        labels: &mut LabelTally,
    ) -> Result<(), RuntimeError> {
        let moments = Moments::of(applied, label);
        self.read_moments(
            params, registry, token, loaded, target, applied, &moments, pinned, labels,
        )
        .await
    }

    /// The frontier of each of `moments`, read over its prefix of `applied`, compared with its
    /// label word and counted in `labels`.
    #[allow(clippy::too_many_arguments)]
    async fn read_moments(
        &self,
        params: &Params,
        registry: &VerbRegistry,
        token: &NamespaceToken,
        loaded: &Loaded,
        target: &Target,
        applied: &[Applied],
        moments: &Moments,
        pinned: bool,
        labels: &mut LabelTally,
    ) -> Result<(), RuntimeError> {
        let operation_id = target.operation_id();
        // The opener is named only by a held step's supplier, which the owed set never reads.
        let opened_by = match target {
            Target::Typed(typed) => typed.opened_by.as_str(),
            Target::Untyped { .. } => "",
        };
        for (moment, (observed_us, word)) in moments.found.iter().enumerate() {
            let observed_us = *observed_us;
            let records = moments.prefix(applied, moment);
            let records = crate::frontier::project_for_read(
                &loaded.definition,
                &loaded.step_types,
                &records,
                pinned,
            )
            .map_err(|message| {
                RuntimeError::Internal(format!("operation {operation_id}: {message}"))
            })?;
            let view = self
                .moment_frontier(
                    params,
                    registry,
                    token,
                    loaded,
                    &records,
                    opened_by,
                    observed_us,
                )
                .await
                .map_err(|error| match error {
                    RuntimeError::Internal(message) => {
                        RuntimeError::Internal(format!("operation {operation_id}: {message}"))
                    }
                    other => other,
                })?;
            labels.add(word, &Owed::of(&view));
        }
        Ok(())
    }

    /// The highest record sequence of one operation, 0 for one with no record: with the
    /// operation's id it makes the population digest, which a record added anywhere changes.
    pub(super) async fn highest_sequence(&self, operation_id: &str) -> Result<i64, RuntimeError> {
        let mut reader = self.runtime.sql().reader().await?;
        let Some(SqlValue::Integer(next)) = reader
            .query_scalar(stmt(
                include_str!("../sql/next-record-sequence.sql"),
                vec![text(operation_id)],
            ))
            .await?
        else {
            return Err(RuntimeError::Internal(format!(
                "operation {operation_id}: expected an integer record sequence"
            )));
        };
        Ok(next - 1)
    }

    /// The frontier of one moment: the records as of its time, read as the frontier reads an
    /// operation pinning the version, the forms at their current revision (A38.2).
    #[allow(clippy::too_many_arguments)]
    async fn moment_frontier(
        &self,
        params: &Params,
        registry: &VerbRegistry,
        token: &NamespaceToken,
        loaded: &Loaded,
        records: &[Applied],
        opened_by: &str,
        as_of_us: i64,
    ) -> Result<Value, RuntimeError> {
        let sought = document_types_sought(&loaded.definition, &loaded.step_types, records)
            .map_err(RuntimeError::Internal)?;
        let named_forms = forms_named(records);
        let (mut requiring, _, forms_of) = read_requiring(
            params,
            registry,
            token,
            &loaded.type_namespace,
            &loaded.definition.id,
            &sought,
            &named_forms,
        )
        .await?;
        let (checks, _) = self
            .check_forms(loaded, records, &forms_of, registry, token)
            .await?;
        requiring.checks = checks;
        let evaluate_with = |places: &Places| {
            evaluate(
                &loaded.definition,
                &loaded.step_types,
                places,
                &requiring,
                records,
                opened_by,
                GroupBy::By,
                as_of_us,
            )
            .map_err(RuntimeError::Internal)
        };
        let unplaced = evaluate_with(&Places::new())?;
        let missing = missing_sought(&unplaced);
        let (places, _, _) = self
            .read_places(loaded, missing, &named_forms, registry, token)
            .await?;
        if places.is_empty() {
            Ok(unplaced)
        } else {
            evaluate_with(&places)
        }
    }
}

/// The moments of one operation (A38.1): each result of the label check about the operation,
/// not about an identity, with its observed time and its word, in section 9's order. A moment's
/// frontier is read over its prefix: every record observed at or before the moment's time,
/// whatever its sequence (A41.1).
pub(super) struct Moments {
    found: Vec<(i64, String)>,
    /// The positions of the records, in observed order.
    by_time: Vec<usize>,
    /// The number of records in each moment's prefix.
    prefixes: Vec<usize>,
}

impl Moments {
    pub(super) fn of(applied: &[Applied], label: &str) -> Self {
        let mut found: Vec<(i64, i64, String)> = applied
            .iter()
            .filter_map(|record| match &record.payload {
                Payload::Observation {
                    word,
                    identity: None,
                    check: Some(check),
                    ..
                } if check == label => Some((record.observed_us, record.sequence, word.clone())),
                _ => None,
            })
            .collect();
        found.sort();
        let mut by_time: Vec<usize> = (0..applied.len()).collect();
        by_time.sort_by_key(|at| applied[*at].observed_us);
        let prefixes = found
            .iter()
            .map(|(observed_us, _, _)| {
                by_time.partition_point(|at| applied[*at].observed_us <= *observed_us)
            })
            .collect();
        Self {
            found: found
                .into_iter()
                .map(|(observed_us, _, word)| (observed_us, word))
                .collect(),
            by_time,
            prefixes,
        }
    }

    /// The records the moments' frontiers are read over, summed over the moments (A41.1).
    pub(super) fn prefix_records(&self) -> usize {
        self.prefixes.iter().sum()
    }

    /// One moment's prefix, in the order `applied` holds the records.
    fn prefix(&self, applied: &[Applied], moment: usize) -> Vec<Applied> {
        let mut positions = self.by_time[..self.prefixes[moment]].to_vec();
        positions.sort_unstable();
        positions
            .into_iter()
            .map(|at| copy_record(&applied[at]))
            .collect()
    }
}

pub(super) fn copy_record(record: &Applied) -> Applied {
    Applied {
        sequence: record.sequence,
        observed_us: record.observed_us,
        key: record.key.clone(),
        recorded_by: record.recorded_by.clone(),
        payload: record.payload.clone(),
    }
}
