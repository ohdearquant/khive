//! `operation.propose` from a change (ADR-222 A37.1 call 2): a later version of a published type,
//! given whole as `change`, measured with its base version over one population (A37.5) and
//! submitted as a kg proposal with the `operation_proposals` row that names it (A37.3). It writes
//! nothing of the type: only an approval publishes.

use serde_json::json;

use super::approving::document_parts;
use super::conformance::measured_type;
use super::conforming::{
    departures, in_version, pins, population_in, record_limit, Reading, Tally, Version,
    POPULATION_LIMIT,
};
use super::proposing::digest_of;
use super::replaying::copy_record;
use super::traces::Lines;
use super::{
    col_text, format_time, now_us, stmt, text, Applied, BTreeMap, Loaded, NamespaceToken,
    OperationPack, OperationSelection, OperationType, Params, Refusal, RuntimeError, SqlValue,
    StepType, Target, Value, VerbRegistry,
};
use crate::definition::{contract_parts, part_diff};
use crate::replay::{check_label_unread, label_results, LabelTally};
use crate::trace::{TraceRecord, Voided};

/// One read of an operation's records, taken once and measured against both versions: the
/// records `conform` reads and the operation's records cut at the same highest sequence.
type OneRead = (Vec<Applied>, Vec<TraceRecord>);

/// The members only a version 1 proposal from one trace group takes (A37.1 call 1).
const FROM_TRACE: [&str; 4] = ["goal", "trace", "voided", "approvers"];

/// The members only a later version from a change takes (A37.1 call 2).
const FROM_CHANGE: [&str; 4] = ["change", "base_version", "population", "label"];

/// Whether a `propose` call is call 2, a later version from a change. A call that gives members
/// of both calls is refused as invalid input, naming them (A37.1).
pub(super) fn is_change_call(params: &Params) -> Result<bool, RuntimeError> {
    let given = |members: &[&'static str]| -> Vec<&'static str> {
        members
            .iter()
            .copied()
            .filter(|member| params.opt_value(member).is_some())
            .collect()
    };
    let from_trace = given(&FROM_TRACE);
    let from_change = given(&FROM_CHANGE);
    if !from_trace.is_empty() && !from_change.is_empty() {
        return Err(params.invalid(format!(
            "{} and {} belong to different calls: a version 1 from a trace group takes goal, trace, voided and approvers, a later version from a change takes change, base_version, population and label",
            from_trace.join(", "),
            from_change.join(", ")
        )));
    }
    Ok(!from_change.is_empty())
}

/// A version as the measure reads it: its definition with every step type that is its own
/// (pinned at the version's own number) written out in place of its pin, and the version left
/// out, so two versions that differ in their number alone read the same (A37.2).
fn comparable(
    definition: &OperationType,
    step_type: impl Fn(&str) -> Option<StepType>,
) -> Result<Value, RuntimeError> {
    let to_value = |value: Result<Value, serde_json::Error>| {
        value.map_err(|error| RuntimeError::Internal(format!("operation type: {error}")))
    };
    let mut value = to_value(serde_json::to_value(definition))?;
    if let Value::Object(map) = &mut value {
        map.remove("version");
    }
    if let Some(steps) = value["steps"].as_array_mut() {
        for step in steps {
            let own = step["step_type"]["version"].as_i64() == Some(definition.version);
            let Some(name) = step["name"].as_str().map(str::to_owned) else {
                continue;
            };
            if let (true, Some(body)) = (own, step_type(&name)) {
                let mut body = to_value(serde_json::to_value(body))?;
                if let Value::Object(map) = &mut body {
                    map.remove("version");
                }
                step["step_type"] = body;
            }
        }
    }
    Ok(value)
}

/// One version read over the population: the conform tally, the operations that conform and
/// those that depart, per variant those that select it and those of them that conform, and the
/// label counts.
struct Side {
    version: Version,
    loaded: Loaded,
    tally: Tally,
    conform: usize,
    depart: usize,
    variants: BTreeMap<String, (usize, usize)>,
    undecided: usize,
    none: usize,
    labels: LabelTally,
}

/// One operation read against one version.
#[derive(Default)]
struct Outcome {
    measured: bool,
    conforms: bool,
    selected: Option<String>,
    gap: Option<String>,
}

impl Side {
    fn new(version: Version, namespace: &str, digest: &str) -> Self {
        let loaded = Loaded {
            operation_id: String::new(),
            namespace: namespace.to_owned(),
            opened_by: String::new(),
            opened_at_us: 0,
            recorded_at_us: None,
            parent: None,
            type_namespace: namespace.to_owned(),
            type_digest: digest.to_owned(),
            definition: version.definition.clone(),
            step_types: version.step_types.clone(),
            typed_by: None,
        };
        let variants = version
            .definition
            .variants
            .iter()
            .map(|variant| (variant.name.clone(), (0, 0)))
            .collect();
        Self {
            version,
            loaded,
            tally: Tally::default(),
            conform: 0,
            depart: 0,
            variants,
            undecided: 0,
            none: 0,
            labels: LabelTally::default(),
        }
    }

    fn has_variants(&self) -> bool {
        !self.version.definition.variants.is_empty()
    }

    /// The counts of this version (A37.5): conform's counts, the operations that conform and
    /// those that depart, the variants, and with a label the replay counts.
    fn reply(self, operations: usize, label: bool) -> Value {
        let has_variants = self.has_variants();
        let mut counts = self.tally.reply(Value::Null, operations);
        if let Value::Object(map) = &mut counts {
            map.remove("type");
            if let Some(kinds) = map.remove("counts") {
                map.insert("departures".to_owned(), kinds);
            }
            map.insert("conform".to_owned(), json!(self.conform));
            map.insert("depart".to_owned(), json!(self.depart));
            if has_variants {
                let variants: Vec<Value> = self
                    .variants
                    .iter()
                    .map(|(name, (selected, conform))| {
                        json!({ "variant": name, "selected": selected, "conform": conform })
                    })
                    .collect();
                map.insert("variants".to_owned(), Value::Array(variants));
                map.insert("variant_undecided".to_owned(), json!(self.undecided));
                map.insert("variant_none".to_owned(), json!(self.none));
            }
            if label {
                map.insert("label".to_owned(), self.labels.counts());
            }
        }
        json!({ "type": self.version.read, "counts": counts })
    }
}

/// Counts by name, the largest first and then by name.
fn largest_first(counts: BTreeMap<String, usize>, member: &str) -> Value {
    let mut counts: Vec<(String, usize)> = counts.into_iter().collect();
    counts.sort_by(|left, right| right.1.cmp(&left.1).then_with(|| left.0.cmp(&right.0)));
    Value::Array(
        counts
            .into_iter()
            .map(|(name, count)| json!({ member: name, "count": count }))
            .collect(),
    )
}

impl OperationPack {
    /// Call 2 of `propose` (A37.1, A37.2, A37.3, A37.5).
    pub(super) async fn propose_change(
        &self,
        params: Params,
        registry: &VerbRegistry,
        token: &NamespaceToken,
    ) -> Result<Value, RuntimeError> {
        let type_id = params.str("type")?;
        let namespace = token.namespace().as_str().to_owned();
        let Some(newest) = self.newest_version(&namespace, &type_id).await? else {
            return Err(params.refused(Refusal::new(
                "type_not_published",
                format!(
                    "{namespace} publishes no version of {type_id}; a version 1 is proposed from a trace group"
                ),
            )));
        };
        let base_version = params.opt_i64("base_version")?.unwrap_or(newest);
        if base_version != newest {
            return Err(params.refused(Refusal::new(
                "base_version_stale",
                format!("the newest version of {type_id} {namespace} publishes is v{newest}, not v{base_version}"),
            )));
        }
        let version = base_version + 1;
        let mut change = params.object("change")?;
        if change.get("id").and_then(Value::as_str) != Some(type_id.as_str()) {
            return Err(params.invalid(format!("change must be the whole type, with id {type_id}")));
        }
        match change.get("version") {
            None | Some(Value::Null) => {}
            Some(given) if given.as_i64() == Some(version) => {}
            Some(given) => {
                return Err(params.refused(Refusal::new(
                    "invalid_version",
                    format!("change gives version {given}; a change against v{base_version} proposes v{version}"),
                )));
            }
        }
        change.insert("version".to_owned(), json!(version));
        let candidate = json!({ "operation_types": [Value::Object(change)] });
        let candidate_digest = digest_of(&candidate)?;
        let (document, held) = self
            .compile_for_read(&params, candidate.clone(), registry, token)
            .await?;
        let (definition, step_types) = measured_type(&params, &document, &held)?;
        let base = self
            .published_type(&params, &type_id, base_version, Some(&namespace), token)
            .await?;
        let proposed_view = comparable(&definition, |step| step_types.get(step).cloned())?;
        let base_view = comparable(&base.definition, |step| base.step_types.get(step).cloned())?;
        if proposed_view == base_view {
            return Err(params.refused(Refusal::new(
                "no_change",
                format!("the change differs from {type_id} v{base_version} in its version alone"),
            )));
        }
        let parts = document_parts(&params, &document, &held)?;
        let base_parts = contract_parts::project(&base.definition, &base.step_types)
            .map_err(|refusal| params.refused(refusal))?;
        let diff = part_diff::diff(&base_parts, &parts);

        let label = params.opt_str("label")?;
        if let Some(label) = &label {
            for held in [&base.definition, &definition] {
                let results =
                    label_results(held, label).map_err(|refusal| params.refused(refusal))?;
                check_label_unread(held, label, &results)
                    .map_err(|refusal| params.refused(refusal))?;
            }
        }

        // The population: every id is read before anything is measured (A37.5).
        let ids = match params.opt_value("population") {
            Some(Value::Array(items)) if items.is_empty() => {
                return Err(population_empty(&params, "population names no operation"))
            }
            Some(_) => population_in(&params, "population")?,
            None => self.typed_to(&params, token, &namespace, &type_id).await?,
        };
        if ids.is_empty() {
            return Err(population_empty(
                &params,
                &format!("no operation the call reads is typed to {type_id}"),
            ));
        }
        let mut targets = Vec::with_capacity(ids.len());
        for id in &ids {
            targets.push(
                self.load_target_with_scope(id, token, OperationSelection::ReadSet)
                    .await?,
            );
        }

        let base_read = json!({
            "namespace": base.namespace,
            "id": type_id,
            "version": base_version,
            "digest": base.digest,
        });
        let proposed_read = json!({
            "namespace": namespace,
            "id": type_id,
            "version": version,
            "digest": candidate_digest,
        });
        let mut sides = [
            Side::new(
                Version {
                    read: base_read,
                    definition: base.definition.clone(),
                    step_types: base.step_types.clone().into_iter().collect(),
                },
                &base.namespace,
                &base.digest,
            ),
            Side::new(
                Version {
                    read: proposed_read,
                    definition,
                    step_types,
                },
                &namespace,
                &candidate_digest,
            ),
        ];

        let mut highest: Vec<(String, i64)> = Vec::with_capacity(targets.len());
        let mut both = 0usize;
        let mut proposed_only = 0usize;
        let mut base_only = 0usize;
        let mut neither = 0usize;
        let mut not_measured = 0usize;
        let mut by_trace: BTreeMap<String, usize> = BTreeMap::new();
        let mut neither_proposed: BTreeMap<String, usize> = BTreeMap::new();
        let mut lines = Lines::default();
        for target in &targets {
            let operation_id = target.operation_id();
            // One read of the operation for both versions (A37.5, A41.3): its highest sequence
            // goes into the evidence digest, and both versions and the trace key read the records
            // it took, so a record appended during the call is in all of them or in none.
            let (applied, sequence) = self.records_and_highest(operation_id).await?;
            highest.push((operation_id.to_owned(), sequence));
            let read: Option<OneRead> = match applied {
                Some(applied) => {
                    let mut records = self.trace_records(operation_id).await?;
                    records.retain(|record| record.sequence <= sequence);
                    Some((applied, records))
                }
                None => None,
            };
            let mut outcomes = Vec::with_capacity(2);
            for side in &mut sides {
                outcomes.push(
                    self.side_reading(
                        &params,
                        registry,
                        token,
                        side,
                        target,
                        read.as_ref(),
                        label.as_deref(),
                    )
                    .await?,
                );
            }
            let proposed = &outcomes[1];
            // An operation either version cannot measure is in no other comparison count.
            if !(outcomes[0].measured && proposed.measured) {
                not_measured += 1;
                continue;
            }
            match (outcomes[0].conforms, proposed.conforms) {
                (true, true) => both += 1,
                (false, true) => proposed_only += 1,
                (true, false) => base_only += 1,
                (false, false) => {
                    neither += 1;
                    let records = read
                        .as_ref()
                        .map_or(&[][..], |(_, records)| records.as_slice());
                    let key = match self
                        .traced(target, records, Voided::Keep, registry, token, &mut lines)
                        .await?
                    {
                        Ok(traced) => traced.key,
                        Err(refusal) => format!("refused:{}", refusal.code),
                    };
                    *by_trace.entry(key).or_default() += 1;
                    if sides[1].has_variants() {
                        let reason = match (&proposed.selected, &proposed.gap) {
                            (Some(_), _) => "selected_departs".to_owned(),
                            (None, Some(gap)) => gap.clone(),
                            (None, None) => "variant_none".to_owned(),
                        };
                        *neither_proposed.entry(reason).or_default() += 1;
                    }
                }
            }
        }
        let operations = targets.len();
        let [base_side, proposed_side] = sides;
        let proposed_has_variants = proposed_side.has_variants();
        let mut neither = json!({
            "count": neither,
            "by_trace": largest_first(by_trace, "trace"),
        });
        if proposed_has_variants {
            neither["proposed"] = largest_first(neither_proposed, "reason");
        }
        let measure = json!({
            "operations": operations,
            "base": base_side.reply(operations, label.is_some()),
            "proposed": proposed_side.reply(operations, label.is_some()),
            "comparison": {
                "both": both,
                "proposed_only": proposed_only,
                "base_only": base_only,
                "neither": neither,
                "not_measured": not_measured,
            },
        });
        highest.sort();
        let evidence_digest = digest_of(&json!({ "population": highest, "label": label }))?;
        let counted_at = now_us();

        // The same change against the same base (A37.3).
        self.check_repeated(
            &params,
            registry,
            token,
            stmt(
                include_str!("../sql/operation-proposals-later-same.sql"),
                vec![
                    text(&namespace),
                    text(&type_id),
                    SqlValue::Integer(base_version),
                    text(&candidate_digest),
                ],
            ),
            &evidence_digest,
            "against the same base version",
        )
        .await?;

        let proposal = json!({
            "type": type_id,
            "version": version,
            "namespace": namespace,
            "candidate": candidate,
            "candidate_digest": candidate_digest,
            "base_version": base_version,
            "base_digest": base.digest,
            "diff": diff,
            "measure": measure,
            "counted": {
                "population": operations,
                "label": label,
                "evidence_digest": evidence_digest,
                "counted_at": format_time(counted_at),
            },
            "effective_from_us": params.time("effective_from")?,
        });
        let base_digest = base.digest.clone();
        let proposal_id = self
            .submit_proposal(
                &params,
                registry,
                token,
                json!({
                    "namespace": namespace,
                    "title": format!("{type_id} version {version}"),
                    "description": format!(
                        "Version {version} of {type_id}, changed from version {base_version} and measured with it over {operations} operations."
                    ),
                    "changeset": {
                        "kind": "add_note",
                        "note": {
                            "kind": "observation",
                            "content": format!("Version {version} of operation type {type_id}, proposed as a change to version {base_version}."),
                            "properties": { "operation_proposal": proposal },
                        },
                    },
                }),
                |proposal_id| {
                    vec![
                        text(proposal_id),
                        text(&namespace),
                        text(&type_id),
                        SqlValue::Integer(version),
                        // A later version is read from no trace group (A37.3).
                        SqlValue::Null,
                        SqlValue::Null,
                        SqlValue::Null,
                        text(&candidate_digest),
                        text(&evidence_digest),
                        SqlValue::Integer(counted_at),
                        SqlValue::Integer(base_version),
                        text(&base_digest),
                    ]
                },
            )
            .await?;

        let mut reply = proposal;
        reply["proposal"] = json!(proposal_id);
        Ok(reply)
    }

    /// The newest version of the operation type `type_id` that `namespace` publishes, or none.
    async fn newest_version(
        &self,
        namespace: &str,
        type_id: &str,
    ) -> Result<Option<i64>, RuntimeError> {
        let mut reader = self.runtime.sql().reader().await?;
        let rows = reader
            .query_all(stmt(
                include_str!("../sql/definition-versions.sql"),
                vec![text(namespace), text(type_id)],
            ))
            .await?;
        for row in &rows {
            if col_text(row, "kind")? == "operation_type" {
                return Ok(Some(super::col_i64(row, "version")?));
            }
        }
        Ok(None)
    }

    /// Every operation the call reads that is typed to `type_id` of `namespace`, opened with it
    /// or typed by a typing record (A37.5); refused past [`POPULATION_LIMIT`].
    async fn typed_to(
        &self,
        params: &Params,
        token: &NamespaceToken,
        namespace: &str,
        type_id: &str,
    ) -> Result<Vec<String>, RuntimeError> {
        let mut reader = self.runtime.sql().reader().await?;
        let rows = reader
            .query_all(stmt(
                include_str!("../sql/operations-typed-to.sql"),
                vec![
                    text(&super::visible_namespaces_json(token)),
                    text(namespace),
                    text(type_id),
                    SqlValue::Integer((POPULATION_LIMIT + 1) as i64),
                ],
            ))
            .await?;
        drop(reader);
        if rows.len() > POPULATION_LIMIT {
            return Err(params.refused(Refusal::new(
                "replay_too_large",
                format!(
                    "more than {POPULATION_LIMIT} operations are typed to {type_id}; name the population"
                ),
            )));
        }
        rows.iter()
            .map(|row| col_text(row, "operation_id").map_err(RuntimeError::from))
            .collect()
    }

    /// One operation read against one version (A37.5): conform's departures, the variant it
    /// selects, and with a label the moments replay compares; counted in `side`. `read` is the
    /// operation's one read, none past the record limit.
    #[allow(clippy::too_many_arguments)]
    async fn side_reading(
        &self,
        params: &Params,
        registry: &VerbRegistry,
        token: &NamespaceToken,
        side: &mut Side,
        target: &Target,
        read: Option<&OneRead>,
        label: Option<&str>,
    ) -> Result<Outcome, RuntimeError> {
        let own = match target {
            Target::Typed(typed) => Some(typed.type_view()),
            Target::Untyped { .. } => None,
        };
        let pinned = pins(own.as_ref(), &side.version.read);
        let Some((applied, records)) = read else {
            side.tally.skip(record_limit());
            return Ok(Outcome::default());
        };
        let applied = in_version(
            target,
            &side.version,
            pinned,
            applied.iter().map(copy_record).collect(),
            records,
        )?;
        let found = match departures(params, &side.version, &applied, pinned)? {
            Reading::Departures(found) => found,
            skipped @ Reading::NotMeasured { .. } => {
                side.tally.skip(skipped);
                return Ok(Outcome::default());
            }
        };
        side.tally.add(&found);
        let (selected, gap) = if side.has_variants() {
            crate::frontier::selected_variant(
                &side.version.definition,
                &side.version.step_types,
                &applied,
                pinned,
            )
            .map_err(|message| {
                RuntimeError::Internal(format!("operation {}: {message}", target.operation_id()))
            })?
        } else {
            (None, None)
        };
        let conforms = found.is_empty() && (!side.has_variants() || selected.is_some());
        if conforms {
            side.conform += 1;
        } else {
            side.depart += 1;
        }
        match (&selected, gap.as_deref()) {
            (Some(name), _) => {
                let held = side.variants.entry(name.clone()).or_default();
                held.0 += 1;
                if conforms {
                    held.1 += 1;
                }
            }
            (None, Some("variant_undecided")) => side.undecided += 1,
            (None, _) if side.has_variants() => side.none += 1,
            (None, _) => {}
        }
        if let Some(label) = label {
            self.label_moments(
                params,
                registry,
                token,
                &side.loaded,
                target,
                &applied,
                pinned,
                label,
                &mut side.labels,
            )
            .await?;
        }
        Ok(Outcome {
            measured: true,
            conforms,
            selected,
            gap,
        })
    }
}

fn population_empty(params: &Params, message: &str) -> RuntimeError {
    params.refused(Refusal::new("population_empty", message.to_owned()))
}
