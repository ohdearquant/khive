//! `operation.propose` (ADR-222 A15.6, Amendment 23): version 1 of a type read from one trace
//! group and submitted as a kg proposal. It writes the kg proposal and one row of
//! `operation_proposals`, and nothing of the type: only an approval publishes (A23.1).

use khive_storage::types::PageRequest;
use khive_storage::EventFilter;
use khive_types::{EventKind, ProposalDecision, ProposalReviewedPayload};
use serde_json::json;
use uuid::Uuid;

use super::conformance::{measure_applied, measured_type};
use super::traces::{forms_namespace, named_forms, read_voided, FormRead, Kept, Lines, Selection};
use super::{
    boxed, col_text, digest, fold, format_time, newest_word_list, now_us, read_fields, reads_form,
    stmt, text, unit_value, Applied, AtomicUnitOp, BTreeMap, BTreeSet, HashMap, NamespaceToken,
    OperationPack, OperationType, Params, Payload, Placed, Refusal, RequestIdentity, RuntimeError,
    SqlValue, Target, Value, VerbRegistry, WordList, WordMeans,
};
use crate::definition::{canonical_json, Slot};
use crate::propose::{self, Bound, By, Forms, Member};
use crate::trace::{change_groups, Filter, TraceRecord, Voided};

/// The most proposals one page of kg `list` gives.
const PROPOSAL_PAGE: usize = 500;

/// The most events of one proposal one page of kg's event log gives.
const EVENT_PAGE: u32 = 500;

/// The digest of a value's canonical form.
pub(super) fn digest_of(value: &Value) -> Result<String, RuntimeError> {
    let canonical = canonical_json(value)
        .map_err(|error| RuntimeError::Internal(format!("canonical form: {error}")))?;
    Ok(digest(canonical.as_bytes()))
}

/// A verb of another pack, dispatched as the caller.
pub(super) async fn as_caller(
    registry: &VerbRegistry,
    token: &NamespaceToken,
    verb: &str,
    args: Value,
) -> Result<Value, RuntimeError> {
    Box::pin(registry.dispatch_with_identity(verb, args, Some(RequestIdentity::from_token(token))))
        .await
}

/// The kg status of each wanted proposal of `namespace`, paging kg `list` until each is found or
/// the list ends. A proposal kg no longer lists has no entry.
pub(super) async fn proposal_statuses(
    registry: &VerbRegistry,
    token: &NamespaceToken,
    namespace: &str,
    wanted: &BTreeSet<&str>,
) -> Result<HashMap<String, String>, RuntimeError> {
    let mut statuses: HashMap<String, String> = HashMap::new();
    let mut offset = 0usize;
    loop {
        let page = as_caller(
            registry,
            token,
            "list",
            // Named, so the list reads the namespace the proposals are written in.
            json!({ "kind": "proposal", "actor": "*", "limit": PROPOSAL_PAGE, "offset": offset,
                "namespace": namespace }),
        )
        .await?;
        let items = page["items"].as_array().cloned().unwrap_or_default();
        for item in &items {
            if let (Some(id), Some(status)) = (item["id"].as_str(), item["status"].as_str()) {
                if wanted.contains(id) {
                    statuses.insert(id.to_owned(), status.to_owned());
                }
            }
        }
        if items.len() < PROPOSAL_PAGE || statuses.len() == wanted.len() {
            break;
        }
        offset += items.len();
    }
    Ok(statuses)
}

fn with_slot(mut view: Value, slot: &Option<String>) -> Value {
    if let Some(slot) = slot {
        view["slot"] = json!(slot);
    }
    view
}

/// The declared source of a line the forms graph states (A23.2): the document type, the form and
/// its revision, the item's page and label, and the digest of the form's source.
fn declared(document_type: &str, form: &str, read: &FormRead, item: Option<&Value>) -> Value {
    json!({
        "document_type": document_type,
        "form": form,
        "revision": read.revision,
        "page": item.map(|item| item["page"].clone()),
        "label": item.map(|item| item["label"].clone()),
        "source_digest": read.sha256,
    })
}

/// A form's items in order of id, so a field two items name takes the same one on every read.
fn sorted_items(read: &FormRead) -> Vec<&Value> {
    let mut items: Vec<(&String, &Value)> = read.items.iter().collect();
    items.sort_by(|a, b| a.0.cmp(b.0));
    items.into_iter().map(|(_, item)| item).collect()
}

fn asks(item: &Value) -> bool {
    item["relation"].as_str().unwrap_or("asks") == "asks"
}

/// The role and qualifier a binding carries: on a typed operation those of its slot (none for a
/// slot given by a relation), and on one opened with no type its own (A15.3).
fn bindings(kept: &Kept) -> Vec<Bound> {
    kept.records
        .iter()
        .filter_map(|record| match &record.payload {
            Payload::Binding {
                slot,
                identity,
                role,
                qualifier,
            } => {
                let (role, qualifier) = match &kept.target {
                    Target::Typed(loaded) => loaded
                        .definition
                        .slot(slot)
                        .filter(|held| held.defined_by.is_none())
                        .map(|held| (held.role.clone(), held.qualifier.clone()))
                        .unwrap_or((None, None)),
                    Target::Untyped { .. } => (role.clone(), qualifier.clone()),
                };
                Some(Bound {
                    identity: identity.clone(),
                    role,
                    qualifier,
                })
            }
            _ => None,
        })
        .collect()
}

/// What each act's `by` names (A15.6, A23.6): on a typed operation the role and qualifier of the
/// slot of the step it was placed on; on one opened with no type the role it gives, or the role
/// and qualifier of the bindings of the slot it names when they give one.
fn acts(kept: &Kept) -> HashMap<i64, By> {
    let mut slots: HashMap<&str, BTreeSet<(String, Option<String>)>> = HashMap::new();
    if let Target::Untyped { .. } = &kept.target {
        for record in &kept.records {
            if let Payload::Binding {
                slot,
                role: Some(role),
                qualifier,
                ..
            } = &record.payload
            {
                slots
                    .entry(slot.as_str())
                    .or_default()
                    .insert((role.clone(), qualifier.clone()));
            }
        }
    }
    kept.records
        .iter()
        .filter_map(|record| {
            let Payload::Act { placed, .. } = &record.payload else {
                return None;
            };
            let by = match &kept.target {
                Target::Typed(loaded) => record
                    .payload
                    .act_steps()
                    .first()
                    .and_then(|step| loaded.step_types.get(*step))
                    .and_then(|step_type| loaded.definition.slot(&step_type.by))
                    .filter(|slot| slot.defined_by.is_none())
                    .and_then(|slot| Some(By::Binding(slot.role.clone()?, slot.qualifier.clone())))
                    .unwrap_or(By::Unknown),
                Target::Untyped { .. } => match placed {
                    Some(Placed {
                        role: Some(role), ..
                    }) => By::Role(role.clone()),
                    Some(Placed { by: Some(by), .. }) => match slots.get(by.as_str()) {
                        Some(held) if held.len() == 1 => held
                            .iter()
                            .next()
                            .map(|(role, qualifier)| By::Binding(role.clone(), qualifier.clone()))
                            .unwrap_or(By::Unknown),
                        _ => By::Unknown,
                    },
                    _ => By::Unknown,
                },
            };
            Some((record.sequence, by))
        })
        .collect()
}

/// An operation's records in the names of the version they are read against (A26.2).
/// Each binding chooses by its own role, qualifier and kind, or by its typed slot's terms.
/// An act naming a slot takes the choice for its identity, or the common choice of that
/// slot's bindings when it names no identity.
pub(super) fn read_names(
    target: &Target,
    version: &OperationType,
    mut records: Vec<Applied>,
) -> Vec<Applied> {
    // A typed slot supplies its own terms and kind even when its bindings differ in kind.
    let typed_slots: HashMap<String, (String, String, Option<String>)> = match target {
        Target::Typed(loaded) => loaded
            .definition
            .slots
            .iter()
            .filter_map(|slot| {
                let role = slot.role.as_ref().filter(|_| slot.defined_by.is_none())?;
                Some((
                    slot.name.clone(),
                    (
                        role.clone(),
                        slot.qualifier.as_deref().map(fold).unwrap_or_default(),
                        slot.kind.clone(),
                    ),
                ))
            })
            .collect(),
        Target::Untyped { .. } => HashMap::new(),
    };
    let mut binding_names: HashMap<i64, Option<String>> = HashMap::new();
    let mut by_identity: HashMap<(String, String, String), Option<String>> = HashMap::new();
    let mut by_slot: HashMap<String, Option<String>> = HashMap::new();
    for record in &records {
        let Payload::Binding {
            slot,
            identity,
            role,
            qualifier,
        } = &record.payload
        else {
            continue;
        };
        let choice = match target {
            Target::Typed(_) => typed_slots.get(slot).and_then(|(role, qualifier, kind)| {
                version_slot(
                    version,
                    role,
                    qualifier,
                    kind.as_deref().or(Some(&identity.kind)),
                )
            }),
            Target::Untyped { .. } => role.as_ref().and_then(|role| {
                version_slot(
                    version,
                    role,
                    &qualifier.as_deref().map(fold).unwrap_or_default(),
                    Some(&identity.kind),
                )
            }),
        };
        binding_names.insert(record.sequence, choice.clone());
        common_choice(
            &mut by_identity,
            (slot.clone(), identity.kind.clone(), identity.key.clone()),
            &choice,
        );
        common_choice(&mut by_slot, slot.clone(), &choice);
    }
    records.retain_mut(|record| {
        match &mut record.payload {
            Payload::Binding {
                slot,
                role,
                qualifier,
                ..
            } => {
                let Some(name) = binding_names.get(&record.sequence).cloned().flatten() else {
                    return false;
                };
                *slot = name;
                *role = None;
                *qualifier = None;
            }
            Payload::Act {
                step,
                steps,
                placed,
                identity,
                ..
            } => {
                // A typed act is read from the slot of the step it was recorded on.
                if let Target::Typed(loaded) = target {
                    if let Some(step_type) = step
                        .iter()
                        .chain(steps.iter())
                        .next()
                        .and_then(|name| loaded.step_types.get(name))
                    {
                        *placed = Some(Placed {
                            act_type: step_type.act.clone(),
                            by: Some(step_type.by.clone()),
                            role: None,
                        });
                    }
                }
                if let Some(placed) = placed {
                    if let Some(by) = placed.by.take() {
                        let from_binding = || {
                            if let Some(identity) = identity.as_ref() {
                                by_identity
                                    .get(&(by.clone(), identity.kind.clone(), identity.key.clone()))
                                    .cloned()
                                    .flatten()
                            } else {
                                by_slot.get(&by).cloned().flatten()
                            }
                        };
                        placed.by = match typed_slots.get(&by) {
                            Some((role, qualifier, Some(kind))) => {
                                version_slot(version, role, qualifier, Some(kind))
                            }
                            Some((role, qualifier, None)) => {
                                version_slot(version, role, qualifier, None).or_else(from_binding)
                            }
                            None => from_binding(),
                        };
                    } else if let Some(role) = &placed.role {
                        let kind = identity.as_ref().map(|identity| identity.kind.as_str());
                        placed.by = version_slot(version, role, "", kind);
                    }
                    placed.role = None;
                    *step = None;
                    steps.clear();
                }
            }
            _ => {}
        }
        true
    });
    records
}

/// A choice is usable only when every binding considered gives the same slot.
fn common_choice<K: std::hash::Hash + Eq>(
    choices: &mut HashMap<K, Option<String>>,
    key: K,
    choice: &Option<String>,
) {
    use std::collections::hash_map::Entry;
    match choices.entry(key) {
        Entry::Vacant(entry) => {
            entry.insert(choice.clone());
        }
        Entry::Occupied(mut entry) if entry.get() != choice => {
            entry.insert(None);
        }
        Entry::Occupied(_) => {}
    }
}

/// The slot of a version that carries a role and folded qualifier. Where two carry them (define
/// allows it across kinds), the one of the bound identity's kind; none where no slot carries them
/// or the kind chooses none.
fn version_slot(
    version: &OperationType,
    role: &str,
    qualifier: &str,
    kind: Option<&str>,
) -> Option<String> {
    let fitting: Vec<&Slot> = version
        .slots
        .iter()
        .filter(|slot| {
            slot.defined_by.is_none()
                && slot.role.as_deref() == Some(role)
                && slot.qualifier.as_deref().map(fold).unwrap_or_default() == qualifier
        })
        .collect();
    let chosen = match fitting.as_slice() {
        [one] => Some(*one),
        _ => fitting
            .iter()
            .copied()
            .find(|slot| slot.kind.is_some() && slot.kind.as_deref() == kind),
    };
    chosen.map(|slot| slot.name.clone())
}

/// An operation's records in the order the measure reads them: a change group that holds an act
/// is read as one unit (A15.4) at the place of its first record, its other records before its
/// acts, so a requirement its act's own change gives is held when the act is done (A23.4).
pub(super) fn in_change_order(records: &[TraceRecord], mut applied: Vec<Applied>) -> Vec<Applied> {
    let (group, _) = change_groups(records);
    let mut group_of: HashMap<i64, usize> = HashMap::new();
    let mut first: HashMap<usize, (i64, i64)> = HashMap::new();
    let mut with_act: BTreeSet<usize> = BTreeSet::new();
    for (index, record) in records.iter().enumerate() {
        let at = group[index];
        group_of.insert(record.sequence, at);
        let place = (record.observed_us, record.sequence);
        first
            .entry(at)
            .and_modify(|held| *held = (*held).min(place))
            .or_insert(place);
        if matches!(record.payload, Payload::Act { .. }) {
            with_act.insert(at);
        }
    }
    applied.sort_by_key(|record| {
        let place = (record.observed_us, record.sequence);
        let is_act = matches!(record.payload, Payload::Act { .. });
        match group_of.get(&record.sequence) {
            Some(at) if with_act.contains(at) => (first[at], is_act, place),
            _ => (place, false, place),
        }
    });
    applied
}

/// A line as the sources hold it, its field under its canonical name.
fn canonical_line(mut line: Value, fields: &BTreeMap<String, (String, String)>) -> Value {
    for member in ["requires", "produces"] {
        if let Some(field) = line[member].as_str() {
            if let Some((name, _)) = fields.get(&fold(field)) {
                line[member] = json!(name);
            }
        }
    }
    line
}

impl OperationPack {
    pub(super) async fn propose(
        &self,
        params: Params,
        registry: &VerbRegistry,
        token: &NamespaceToken,
    ) -> Result<Value, RuntimeError> {
        // A later version from a change is the second of propose's calls (A37.1).
        if super::changing::is_change_call(&params)? {
            return self.propose_change(params, registry, token).await;
        }
        let goal = params.str("goal")?;
        let trace = params.str("trace")?;
        let voided = read_voided(&params)?;
        let type_id = params.str("type")?;
        let approvers = match params.opt_value("approvers") {
            None => None,
            Some(Value::Object(map)) => Some(Value::Object(map.clone())),
            Some(_) => return Err(params.invalid("approvers must be an object")),
        };
        let namespace = token.namespace().as_str().to_owned();

        // A later version is proposed against the current one, by replay (A23.7).
        if self.type_published(&namespace, &type_id).await? {
            return Err(params.refused(Refusal::new(
                "type_published",
                format!("{type_id} has a published version in {namespace}; a later version is proposed against the current one, by replay"),
            )));
        }

        let selection = Selection {
            voided,
            goal: Some(goal.clone()),
            filter: Filter::default(),
            typed: None,
            identity: None,
        };
        let mut lines = Lines::default();
        let read = self
            .traces_read(
                &params,
                &selection,
                registry,
                token,
                &mut lines,
                Some(&trace),
            )
            .await?;
        let counted_at = now_us();
        if read.kept.is_empty() {
            return Err(params.refused(Refusal::new(
                "trace_unknown",
                format!(
                    "no group of operation.traces under goal {goal} and voided={} carries the trace {trace}",
                    voided.as_str()
                ),
            )));
        }
        let n = read.kept.len();
        let of = read.matched.len();
        let group: BTreeSet<&str> = read
            .kept
            .iter()
            .map(|kept| kept.target.operation_id())
            .collect();
        let matched: BTreeSet<&str> = read.matched.iter().map(String::as_str).collect();
        let set_digest = digest_of(&json!({ "group": group, "matched": matched }))?;
        let traces_digest = digest_of(&read.reply)?;

        // The group's operations, each with what the forms graph says of its document types.
        let mut words: HashMap<String, Option<WordList>> = HashMap::new();
        let mut read_members = Vec::with_capacity(n);
        for kept in &read.kept {
            let forms = self.member_forms(kept, registry, token, &mut lines).await?;
            let reached = self.reached(kept, &mut words).await?;
            read_members.push((bindings(kept), acts(kept), reached, forms));
        }
        let members: Vec<Member<'_>> = read
            .kept
            .iter()
            .zip(read_members)
            .map(|(kept, (bindings, acts, reached, forms))| Member {
                operation: kept.target.operation_id(),
                records: &kept.records,
                elements: &kept.traced.read.elements,
                before: &kept.traced.before,
                pairs: &kept.traced.pairs,
                bindings,
                acts,
                reached,
                forms,
            })
            .collect();
        let built = propose::build(&trace, &members).map_err(|refusal| params.refused(refusal))?;

        // A21.1 requires a proposal to carry approvers, and A15.6 gives no default.
        let Some(approvers) = approvers else {
            let mut parts: BTreeSet<String> = built
                .steps
                .iter()
                .map(|step| format!("slot:{}", step.by))
                .collect();
            parts.insert("outcome".to_owned());
            return Err(params.refused(Refusal::new(
                "approver_part_missing",
                format!(
                    "contract parts with no allowed role: {}; a proposal names the roles that may approve each part",
                    parts.into_iter().collect::<Vec<_>>().join(", ")
                ),
            )));
        };

        // Each requirement takes the field's value type, read as define reads it (A23.4).
        let named: BTreeSet<String> = built
            .steps
            .iter()
            .flat_map(|step| {
                step.requires
                    .iter()
                    .map(|(field, _)| field.clone())
                    .chain(step.produces.iter().map(|(field, _, _)| field.clone()))
            })
            .collect();
        let fields = read_fields(&params, &named, registry, token).await?;
        let canonical = |field: &str| {
            fields
                .get(&fold(field))
                .map_or_else(|| field.to_owned(), |(name, _)| name.clone())
        };
        let steps: Vec<Value> = built
            .steps
            .iter()
            .map(|step| {
                let requires: Vec<Value> = step
                    .requires
                    .iter()
                    .map(|(field, slot)| {
                        let value_type = fields
                            .get(&fold(field))
                            .map(|(_, value_type)| value_type.clone())
                            .unwrap_or_default();
                        with_slot(
                            json!({ "field": canonical(field), "value_type": value_type }),
                            slot,
                        )
                    })
                    .collect();
                let produces: Vec<Value> = step
                    .produces
                    .iter()
                    .map(|(field, slot, class)| {
                        with_slot(json!({ "field": canonical(field), "class": class }), slot)
                    })
                    .collect();
                let mut view = json!({
                    "name": step.name,
                    "act": step.act,
                    "by": step.by,
                    "after": step.after,
                    "outcome": step.outcome,
                    "requires": requires,
                    "produces": produces,
                });
                if let Some(document_type) = &step.document_type {
                    view["document_type"] = json!(document_type);
                }
                view
            })
            .collect();
        // The status words the group's operations recorded, so the type takes the words its
        // operations already use.
        let status_words: BTreeSet<&str> = read
            .kept
            .iter()
            .flat_map(|kept| kept.records.iter())
            .filter_map(|record| match &record.payload {
                Payload::Observation { word, .. } => Some(word.as_str()),
                _ => None,
            })
            .collect();
        let mut candidate = json!({
            "operation_types": [{
                "id": type_id,
                "version": 1,
                "slots": built.slots,
                "steps": steps,
                "approvers": approvers,
            }]
        });
        if !status_words.is_empty() {
            candidate["operation_types"][0]["status_words"] = json!(status_words);
        }
        let (document, held) = self
            .compile_for_read(&params, candidate.clone(), registry, token)
            .await?;
        let (definition, step_types) = measured_type(&params, &document, &held)?;
        let candidate_digest = digest_of(&candidate)?;

        // The measure: the compiled candidate over all N operations of the goal (A15.6).
        let mut measured = Vec::with_capacity(of);
        let mut departed = 0usize;
        for operation in &read.matched {
            let target = self
                .load_target_with_scope(operation, token, super::OperationSelection::ReadSet)
                .await?;
            let records = self.trace_records(operation).await?;
            // The records the trace read counted: every applying record, whatever its observed
            // time, so an operation is measured on what it was grouped by.
            let applied = match self.measure_records(operation, i64::MAX, &params).await {
                Ok(applied) => read_names(&target, &definition, in_change_order(&records, applied)),
                Err(RuntimeError::InvalidInput(message)) => {
                    measured.push(json!({ "operation": operation, "not_measured": message }));
                    continue;
                }
                Err(error) => return Err(error),
            };
            match measure_applied(&params, &definition, &step_types, &applied) {
                Ok(mut measure) => {
                    let departures = measure["departures"].take();
                    if departures.as_array().is_some_and(|held| !held.is_empty()) {
                        departed += 1;
                    }
                    measured.push(json!({ "operation": operation, "departures": departures }));
                }
                Err(RuntimeError::InvalidInput(message)) => {
                    measured.push(json!({ "operation": operation, "not_measured": message }));
                }
                Err(error) => return Err(error),
            }
        }
        let measure = json!({ "of": of, "departed": departed, "operations": measured });

        // The same change against the same base (A23.1).
        self.check_repeated(
            &params,
            registry,
            token,
            stmt(
                include_str!("../sql/operation-proposals-same.sql"),
                [
                    namespace.as_str(),
                    type_id.as_str(),
                    goal.as_str(),
                    trace.as_str(),
                    voided.as_str(),
                    candidate_digest.as_str(),
                ]
                .into_iter()
                .map(text)
                .collect(),
            ),
            &set_digest,
            "from the same goal, trace and mode",
        )
        .await?;

        // The observed source every line carries (A15.6), and the lines with their sources.
        let group_view = read.reply["groups"]
            .as_array()
            .and_then(|groups| groups.iter().find(|held| held["key"] == json!(trace)))
            .cloned()
            .unwrap_or(Value::Null);
        let mut observed = json!({
            "producer": "traces",
            "goal": goal,
            "trace": trace,
            "voided": voided.as_str(),
            "n": n,
            "of": of,
            "reordered": group_view["reordered"],
            "counted_at": format_time(counted_at),
            "set_digest": set_digest,
            "traces_digest": traces_digest,
        });
        if voided == Voided::Drop {
            observed["left_out"] = Value::Array(
                read.kept
                    .iter()
                    .filter(|kept| !kept.traced.read.sent_back.is_empty())
                    .map(|kept| {
                        json!({
                            "operation": kept.target.operation_id(),
                            "sequences": kept.traced.read.sent_back,
                        })
                    })
                    .collect(),
            );
        }
        let sources: Vec<Value> = built
            .lines
            .iter()
            .map(|(line, declared, on_document)| {
                let mut entry = json!({
                    "line": canonical_line(line.clone(), &fields),
                    "observed": observed,
                });
                if let Some(declared) = declared {
                    entry["declared"] = declared.clone();
                }
                // An after read from acts on one document names the pairs it read (A44.5).
                if let Some(pairs) = on_document {
                    entry["observed"]["on_document_order"] = pairs.clone();
                }
                entry
            })
            .collect();
        let partial: Vec<Value> = built
            .partial
            .into_iter()
            .map(|line| canonical_line(line, &fields))
            .collect();
        let order_not_observed: Vec<Value> = built
            .order_not_observed
            .into_iter()
            .map(|line| canonical_line(line, &fields))
            .collect();
        let counted = json!({
            "goal": goal,
            "trace": trace,
            "voided": voided.as_str(),
            "n": n,
            "of": of,
            "group": group,
            "matched": matched,
            "set_digest": set_digest,
            "traces_digest": traces_digest,
            "counted_at": format_time(counted_at),
        });
        let proposal = json!({
            "type": type_id,
            "version": 1,
            "namespace": namespace,
            "candidate": candidate,
            "candidate_digest": candidate_digest,
            "sources": sources,
            "partial": partial,
            "unbound": built.unbound,
            "order_not_observed": order_not_observed,
            "measure": measure,
            "counted": counted,
            "effective_from_us": params.time("effective_from")?,
        });

        let proposal_id = self
            .submit_proposal(
                &params,
                registry,
                token,
                json!({
                    "namespace": namespace,
                    "title": format!("{type_id} version 1"),
                    "description": format!(
                        "Version 1 of {type_id}, read from the trace group {trace} of goal {goal} (voided={}): {n} of {of} operations.",
                        voided.as_str()
                    ),
                    "changeset": {
                        "kind": "add_note",
                        "note": {
                            "kind": "observation",
                            "content": format!("Version 1 of operation type {type_id}, proposed from a trace group of goal {goal}."),
                            "properties": { "operation_proposal": proposal },
                        },
                    },
                }),
                |proposal_id| {
                    vec![
                        text(proposal_id),
                        text(&namespace),
                        text(&type_id),
                        SqlValue::Integer(1),
                        text(&goal),
                        text(&trace),
                        text(voided.as_str()),
                        text(&candidate_digest),
                        text(&set_digest),
                        SqlValue::Integer(counted_at),
                        // A version 1 names no base version (A37.3).
                        SqlValue::Null,
                        SqlValue::Null,
                    ]
                },
            )
            .await?;

        let mut reply = proposal;
        reply["proposal"] = json!(proposal_id);
        Ok(reply)
    }

    /// Submit the kg proposal `submission` describes, as the caller, and write the
    /// `operation_proposals` row `row` gives for its id (A23.1). `submission` names the namespace
    /// the call writes: a dispatch with no namespace of its own writes local. A kg proposal whose
    /// row cannot be written is withdrawn, and the call fails with the row's error.
    pub(super) async fn submit_proposal(
        &self,
        params: &Params,
        registry: &VerbRegistry,
        token: &NamespaceToken,
        submission: Value,
        row: impl FnOnce(&str) -> Vec<SqlValue>,
    ) -> Result<String, RuntimeError> {
        let namespace = submission["namespace"].clone();
        let submitted = as_caller(registry, token, "propose", submission).await?;
        let proposal_id = submitted["full_id"]
            .as_str()
            .ok_or_else(|| {
                RuntimeError::Internal(format!("kg propose returned no full_id: {submitted}"))
            })?
            .to_owned();
        let row = row(&proposal_id);
        let verb = params.verb.clone();
        let op: AtomicUnitOp = Box::new(move |writer| {
            Box::pin(async move {
                writer
                    .execute(stmt(
                        include_str!("../sql/operation-proposal-insert.sql"),
                        row,
                    ))
                    .await?;
                Ok(boxed(Value::Null))
            })
        });
        let written: Result<(), RuntimeError> = async {
            let out = self.run_unit(op).await?;
            unit_value(out, &verb)?;
            Ok(())
        }
        .await;
        if let Err(error) = written {
            // A kg proposal with no row is none of this pack's, and the sameness check, which
            // reads the rows, does not see it. It is withdrawn, so kg lists it closed, and the
            // call fails with the row's error (A23.1).
            let withdrawn = as_caller(
                registry,
                token,
                "withdraw",
                json!({
                    "namespace": namespace,
                    "id": proposal_id,
                    "rationale": "operation.propose could not record this proposal",
                }),
            )
            .await;
            return Err(match withdrawn {
                Ok(_) => error,
                Err(left) => RuntimeError::Internal(format!(
                    "{error}; the kg proposal {proposal_id} has no row and is still open: {left}"
                )),
            });
        }
        Ok(proposal_id)
    }

    /// Whether `namespace` publishes a version of the operation type `type_id`.
    async fn type_published(&self, namespace: &str, type_id: &str) -> Result<bool, RuntimeError> {
        let mut reader = self.runtime.sql().reader().await?;
        let rows = reader
            .query_all(stmt(
                include_str!("../sql/definition-versions.sql"),
                vec![text(namespace), text(type_id)],
            ))
            .await?;
        for row in &rows {
            if col_text(row, "kind")? == "operation_type" {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Refuse `proposal_repeated` (A23.1, A37.3) when a proposal `same` selects (for a version 1,
    /// one for the same type in the same namespace, from the same goal, trace and mode, with the
    /// same candidate digest; for a later version, one for the same type in the same namespace
    /// against the same base version, with the same candidate digest) is open, or was rejected
    /// over the same set counted. A withdrawn one does not refuse. For a proposal kg no longer
    /// lists, the decision is read from kg's event log, which keeps it after cleanup; one whose
    /// log holds no decision refuses as an open one would. `alike` says what the two share.
    pub(super) async fn check_repeated(
        &self,
        params: &Params,
        registry: &VerbRegistry,
        token: &NamespaceToken,
        same: khive_storage::SqlStatement,
        set_digest: &str,
        alike: &str,
    ) -> Result<(), RuntimeError> {
        let mut reader = self.runtime.sql().reader().await?;
        let rows = reader.query_all(same).await?;
        drop(reader);
        if rows.is_empty() {
            return Ok(());
        }
        let mut earlier = Vec::with_capacity(rows.len());
        for row in &rows {
            earlier.push((col_text(row, "proposal_id")?, col_text(row, "set_digest")?));
        }
        let wanted: BTreeSet<&str> = earlier.iter().map(|(id, _)| id.as_str()).collect();
        let mut statuses =
            proposal_statuses(registry, token, token.namespace().as_str(), &wanted).await?;
        for id in &wanted {
            if statuses.contains_key(*id) {
                continue;
            }
            if let Some(decision) = self.logged_decision(token, id).await? {
                statuses.insert((*id).to_owned(), decision.to_owned());
            }
        }
        for (id, held_set) in &earlier {
            let status = statuses.get(id).map(String::as_str);
            let repeated = match status {
                Some("withdrawn") => false,
                Some("rejected") => held_set == set_digest,
                // Open, under review, approved or applied; or listed nowhere with no decision
                // logged.
                _ => true,
            };
            if repeated {
                return Err(params.refused(Refusal::new(
                    "proposal_repeated",
                    format!(
                        "proposal {id} ({}) is the same change {alike}; it is made again once it is withdrawn, or after a rejection once the set counted changes",
                        status.unwrap_or("no decision logged")
                    ),
                )));
            }
        }
        Ok(())
    }

    /// The decision kg's event log holds for a proposal of the token's namespace: `withdrawn`,
    /// `rejected` or `applied`, or none when it holds none of them.
    pub(super) async fn logged_decision(
        &self,
        token: &NamespaceToken,
        id: &str,
    ) -> Result<Option<&'static str>, RuntimeError> {
        let uuid = Uuid::parse_str(id)
            .map_err(|error| RuntimeError::Internal(format!("proposal id {id}: {error}")))?;
        let events = self.runtime.events(token)?;
        let mut decision = None;
        let mut offset = 0u64;
        loop {
            let page = events
                .query_events(
                    EventFilter {
                        kinds: vec![
                            EventKind::ProposalWithdrawn,
                            EventKind::ProposalReviewed,
                            EventKind::ProposalApplied,
                        ],
                        payload_proposal_id: Some(uuid),
                        ..Default::default()
                    },
                    PageRequest {
                        offset,
                        limit: EVENT_PAGE,
                    },
                )
                .await
                .map_err(RuntimeError::Storage)?;
            let count = page.items.len();
            for event in page.items {
                match event.kind {
                    EventKind::ProposalWithdrawn => return Ok(Some("withdrawn")),
                    EventKind::ProposalReviewed => {
                        let reviewed: ProposalReviewedPayload =
                            serde_json::from_value(event.payload).map_err(|error| {
                                RuntimeError::Internal(format!(
                                    "a review of proposal {id} in kg's event log: {error}"
                                ))
                            })?;
                        if reviewed.decision == ProposalDecision::Reject {
                            return Ok(Some("rejected"));
                        }
                    }
                    EventKind::ProposalApplied => decision = Some("applied"),
                    _ => {}
                }
            }
            if count < EVENT_PAGE as usize {
                return Ok(decision);
            }
            offset += count as u64;
        }
    }

    /// The first observation of an operation whose word means reached in the newest word list of
    /// its namespace, in section 9's order, or none.
    async fn reached(
        &self,
        kept: &Kept,
        words: &mut HashMap<String, Option<WordList>>,
    ) -> Result<Option<(i64, i64)>, RuntimeError> {
        let namespace = kept.target.namespace().to_owned();
        let list = match words.get(&namespace) {
            Some(list) => list.clone(),
            None => {
                let list = newest_word_list(&self.runtime, &namespace)
                    .await?
                    .map(|(_, list)| list);
                words.insert(namespace, list.clone());
                list
            }
        };
        let Some(list) = list else {
            return Ok(None);
        };
        Ok(kept
            .records
            .iter()
            .filter_map(|record| match &record.payload {
                Payload::Observation { word, .. }
                    if list
                        .words
                        .iter()
                        .any(|held| held.word == *word && held.means == WordMeans::Reached) =>
                {
                    Some((record.observed_us, record.sequence))
                }
                _ => None,
            })
            .min())
    }

    /// What the forms graph says of an operation's document types and fields (A23.2, A23.4), read
    /// in the namespace that holds its document types, through the forms it reads each type by.
    async fn member_forms(
        &self,
        kept: &Kept,
        registry: &VerbRegistry,
        token: &NamespaceToken,
        lines: &mut Lines,
    ) -> Result<Forms, RuntimeError> {
        let namespace = forms_namespace(&kept.target).to_owned();
        let named = named_forms(&kept.records);
        let mut forms = Forms::default();
        let document_types: BTreeSet<String> = kept
            .traced
            .read
            .elements
            .iter()
            .filter(|element| element.element.0.is_some())
            .filter_map(|element| element.element.1.clone())
            .collect();
        for document_type in &document_types {
            let Some(node) = lines
                .node(registry, token, &namespace, document_type)
                .await?
            else {
                continue;
            };
            let read_by: Vec<String> = node["node"]["forms"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|form| form["form_id"].as_str().map(str::to_owned))
                .filter(|form| reads_form(&named, document_type, form))
                .collect();
            let mut asked = BTreeMap::new();
            for form in read_by {
                let read = lines.form(registry, token, &namespace, &form).await?;
                for item in sorted_items(&read) {
                    let Some(field) = item["field"].as_str().filter(|_| asks(item)) else {
                        continue;
                    };
                    asked
                        .entry(fold(field))
                        .or_insert_with(|| declared(document_type, &form, &read, Some(item)));
                }
            }
            forms.asked.insert(document_type.clone(), asked);
            let mut requiring = BTreeMap::new();
            for row in node["node"]["requires"].as_array().into_iter().flatten() {
                let (Some(form), Some(required)) =
                    (row["form"].as_str(), row["document_type"].as_str())
                else {
                    continue;
                };
                if !reads_form(&named, document_type, form) {
                    continue;
                }
                let read = lines.form(registry, token, &namespace, form).await?;
                let item = row["item"].as_str().and_then(|item| read.items.get(item));
                let mut source = declared(document_type, form, &read, item);
                source["revision"] = row["revision"].clone();
                source["requires"] = json!(required);
                requiring.entry(required.to_owned()).or_insert(source);
            }
            forms.requiring.insert(document_type.clone(), requiring);
        }
        let fields: BTreeSet<String> = kept
            .records
            .iter()
            .filter(|record| record.change.is_some())
            .filter_map(|record| match &record.payload {
                Payload::Fact { field, .. } => Some(field.clone()),
                _ => None,
            })
            .collect();
        for field in fields {
            let folded = fold(&field);
            let mut stated = BTreeMap::new();
            for (document_type, form) in lines
                .stating_forms(registry, token, &namespace, &field, &named)
                .await?
            {
                let read = lines.form(registry, token, &namespace, &form).await?;
                let item = sorted_items(&read).into_iter().find(|item| {
                    !asks(item)
                        && item["field"]
                            .as_str()
                            .is_some_and(|held| fold(held) == folded)
                });
                stated
                    .entry(document_type.clone())
                    .or_insert_with(|| declared(&document_type, &form, &read, item));
            }
            forms.stated.insert(folded, stated);
        }
        Ok(forms)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colliding_identity_references_choose_their_own_slots() {
        let version: OperationType = serde_json::from_value(json!({
            "kind": "operation_type", "id": "signing", "version": 1,
            "slots": [
                {"name": "person", "kind": "person", "role": "applicant",
                    "repeats": true, "required": true},
                {"name": "department", "kind": "person:dept", "role": "applicant",
                    "repeats": true, "required": true}
            ],
            "steps": [], "rules": []
        }))
        .expect("operation type");
        let target = Target::Untyped {
            operation_id: "operation".to_owned(),
            namespace: "local".to_owned(),
        };
        let person = json!({"kind": "person", "key": "dept:boss"});
        let department = json!({"kind": "person:dept", "key": "boss"});
        let payloads = vec![
            json!({"kind": "binding", "slot": "applicants", "role": "applicant",
                "identity": person}),
            json!({"kind": "binding", "slot": "applicants", "role": "applicant",
                "identity": department}),
            json!({"kind": "act", "placed": {"act_type": "sign", "by": "applicants"},
                "identity": person}),
            json!({"kind": "act", "placed": {"act_type": "sign", "by": "applicants"},
                "identity": department}),
            json!({"kind": "act", "placed": {"act_type": "sign", "by": "applicants"}}),
        ];
        let records = payloads
            .into_iter()
            .enumerate()
            .map(|(index, payload)| Applied {
                sequence: index as i64 + 1,
                observed_us: 0,
                key: index.to_string(),
                recorded_by: None,
                payload: serde_json::from_value(payload).expect("payload"),
            })
            .collect();
        let read: Vec<Value> = read_names(&target, &version, records)
            .iter()
            .map(|record| serde_json::to_value(&record.payload).expect("payload"))
            .collect();
        assert_eq!(
            read,
            vec![
                json!({"kind": "binding", "slot": "person", "identity": person}),
                json!({"kind": "binding", "slot": "department", "identity": department}),
                json!({"kind": "act", "placed": {"act_type": "sign", "by": "person"},
                "identity": person}),
                json!({"kind": "act", "placed": {"act_type": "sign", "by": "department"},
                "identity": department}),
                json!({"kind": "act", "placed": {"act_type": "sign"}}),
            ]
        );
    }
}
