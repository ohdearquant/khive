//! The internal history measure. Candidate placement uses the full selected read; pinned reads
//! retain recorded placement. Historical checks use the strict prefix before each real act.
//! Document holds are deliberately absent (A9.2). No records or synthetic void rows are made.

use super::*;

fn copy_record(record: &Applied, payload: Payload) -> Applied {
    Applied {
        sequence: record.sequence,
        observed_us: record.observed_us,
        key: record.key.clone(),
        recorded_by: record.recorded_by.clone(),
        payload,
    }
}

#[allow(clippy::too_many_arguments)]
fn project(
    definition: &OperationType,
    step_types: &HashMap<String, StepType>,
    records: &[Applied],
    order: &[String],
    activated: &HashSet<&str>,
    asks: impl Fn(&str) -> bool,
    preserve_placement: bool,
    preserve_unasked: bool,
) -> Vec<Applied> {
    records
        .iter()
        .map(|record| {
            let mut payload = record.payload.clone();
            if let Payload::Act {
                step,
                steps,
                placed,
                ..
            } = &mut payload
            {
                if preserve_placement && (step.is_some() || !steps.is_empty()) {
                    if !preserve_unasked {
                        if step.as_deref().is_some_and(|name| !asks(name)) {
                            *step = None;
                        }
                        steps.retain(|name| asks(name));
                    }
                } else if let Some(placed) = placed {
                    *step = None;
                    *steps = match placement::fit_act(
                        definition,
                        step_types,
                        order,
                        &asks,
                        |name| activated.contains(name),
                        placed,
                    ) {
                        Placement::On(names) => names,
                        Placement::Ambiguous(_) | Placement::Unplaced => Vec::new(),
                    };
                } else {
                    if step
                        .as_deref()
                        .is_some_and(|name| !order.iter().any(|held| held == name) || !asks(name))
                    {
                        *step = None;
                    }
                    steps.retain(|name| order.contains(name) && asks(name));
                }
            }
            copy_record(record, payload)
        })
        .collect()
}

/// `about` is already a stored A15.3 reference, not a guess from a candidate's status words.
/// It targets exact caller keys, even when its observed time sorts before the referenced act.
/// Both must be in this read's cut; the first applying void reason remains the one held.
pub(super) fn void_sent_back(state: &mut State, records: &[Applied]) {
    let positions: HashMap<i64, usize> = records
        .iter()
        .enumerate()
        .map(|(position, record)| (record.sequence, position))
        .collect();
    let acts: HashMap<&str, i64> = records
        .iter()
        .filter(|record| matches!(record.payload, Payload::Act { .. }))
        .map(|record| (record.key.as_str(), record.sequence))
        .collect();
    let mut voids: HashMap<i64, (usize, i64)> = HashMap::new();
    for (position, record) in records.iter().enumerate() {
        if let Payload::Observation {
            about: Some(keys), ..
        } = &record.payload
        {
            for key in keys {
                if let Some(sequence) = acts.get(key.as_str()) {
                    voids
                        .entry(*sequence)
                        .or_insert((position, record.sequence));
                }
            }
        }
    }
    for act in state.acts.values_mut().flatten() {
        let Some((position, sequence)) = voids.get(&act.sequence) else {
            continue;
        };
        if act
            .voided_by
            .and_then(|prior| positions.get(&prior))
            .is_none_or(|prior| position < prior)
        {
            act.voided_by = Some(*sequence);
        }
    }
}

fn evidence(
    kind: &str,
    record: &Applied,
    step: Option<&str>,
    identity: Option<&Identity>,
) -> Value {
    let mut item = json!({"kind": kind, "sequence": record.sequence,
        "observed_at_us": record.observed_us, "recorded_by": record.recorded_by});
    if let Some(step) = step {
        item["step"] = json!(step);
    }
    if let Some(identity) = identity {
        item["identity"] = json!(identity);
    }
    item
}

fn matches_unit(unit: &Unit, identity: Option<&Identity>, repeats: bool) -> bool {
    match (&unit.identity, identity) {
        (None, _) => !repeats,
        (Some(_), None) => !repeats,
        (Some(bound), Some(actor)) => bound.identity_key() == actor.identity_key(),
    }
}

/// An actual act remains measurable when its repeating binding is later in observed order.
/// Use its recorded identity without adding a binding to the historical state.
fn acting_unit(
    context: &Context<'_>,
    rules: &[(usize, &Rule)],
    step: &str,
    step_type: &StepType,
    identity: Option<&Identity>,
    repeats: bool,
) -> Unit {
    let skipped = rules
        .iter()
        .filter(|(_, rule)| rule.action == Action::Skip)
        .find_map(|(index, rule)| {
            context
                .firing_alternative(rule, &step_type.by, identity)
                .map(|alternative| Asked::Skipped {
                    rule: *index,
                    alternative,
                })
        });
    let asked = skipped.unwrap_or_else(|| {
        let has_activate = rules
            .iter()
            .any(|(_, rule)| rule.action == Action::Activate);
        if !has_activate
            || rules
                .iter()
                .filter(|(_, rule)| rule.action == Action::Activate)
                .any(|(_, rule)| {
                    context
                        .firing_alternative(rule, &step_type.by, identity)
                        .is_some()
                })
        {
            Asked::Yes
        } else {
            Asked::NotActivated
        }
    });
    Unit {
        identity: identity.cloned(),
        asked,
        act: context
            .state
            .unit_act(step, identity.map(Identity::identity_key).as_ref(), repeats)
            .map(|act| act.sequence),
        inferred: None,
        activation: None,
    }
}

/// Common-step completion may select a variant. Its inference roots must obey the same
/// historical asked rule before that selection, without reading any variant's own acts.
fn common_exclusions(
    definition: &OperationType,
    step_types: &HashMap<String, StepType>,
    records: &[Applied],
) -> Result<inference::Excluded, String> {
    let mut excluded = inference::Excluded::new();
    if definition.variants.is_empty() {
        return Ok(excluded);
    }
    let common = variants::Selection::pending(definition);
    for (position, record) in records.iter().enumerate() {
        let Payload::Act { identity, .. } = &record.payload else {
            continue;
        };
        let names = record.payload.act_steps();
        if names.is_empty() {
            continue;
        }
        let before = evaluate_steps_with_selection(
            definition,
            step_types,
            &records[..position],
            Some(&common),
            true,
            Some(&excluded),
        )?;
        let context = Context {
            state: &before.state,
            evals: &before.evals,
            definition,
            step_types,
        };
        for name in names {
            let Some(step_type) = step_types.get(name) else {
                continue;
            };
            let Some(eval) = before.evals.get(name) else {
                continue;
            };
            let repeats = definition
                .slot(&step_type.by)
                .is_some_and(|slot| slot.repeats);
            let rules = before
                .rules_by_step
                .get(name)
                .map(Vec::as_slice)
                .unwrap_or_default();
            let asked = eval
                .units
                .iter()
                .find(|unit| matches_unit(unit, identity.as_ref(), repeats))
                .map(|unit| unit.asked)
                .unwrap_or_else(|| {
                    acting_unit(&context, rules, name, step_type, identity.as_ref(), repeats).asked
                });
            if asked != Asked::Yes {
                excluded
                    .entry(name.to_owned())
                    .or_default()
                    .insert(record.sequence);
            }
        }
    }
    Ok(excluded)
}

pub(crate) fn measure(
    definition: &OperationType,
    step_types: &HashMap<String, StepType>,
    records: &[Applied],
) -> Result<Value, String> {
    measure_with_placement(definition, step_types, records, false)
}

pub(crate) fn measure_pinned(
    definition: &OperationType,
    step_types: &HashMap<String, StepType>,
    records: &[Applied],
) -> Result<Value, String> {
    measure_with_placement(definition, step_types, records, true)
}

/// An operation's records as a read of `definition` takes them: acts given by act type placed
/// on its steps, and acts recorded on steps it does not ask left on none. `pinned` keeps the steps
/// the acts were recorded on, as a read of the version the operation pins does (A15.8, A26.2).
/// `operation.replay` reads the frontier of each moment from these records (A38.2).
pub(crate) fn project_for_read(
    definition: &OperationType,
    step_types: &HashMap<String, StepType>,
    records: &[Applied],
    pinned: bool,
) -> Result<Vec<Applied>, String> {
    projected(definition, step_types, records, pinned).map(|(projected, _)| projected)
}

/// The variant a read of `definition` selects over an operation's records, as the measure
/// selects it: its name, or the kind of the gap that left none selected (`variant_undecided`,
/// `variant_none`). `operation.propose` counts operations by it (ADR-222 A37.5).
pub(crate) fn selected_variant(
    definition: &OperationType,
    step_types: &HashMap<String, StepType>,
    records: &[Applied],
    pinned: bool,
) -> Result<(Option<String>, Option<String>), String> {
    let (_, selected) = projected(definition, step_types, records, pinned)?;
    Ok((
        selected.name.clone(),
        selected.gap_kind().map(str::to_owned),
    ))
}

fn projected(
    definition: &OperationType,
    step_types: &HashMap<String, StepType>,
    records: &[Applied],
    preserve_placement: bool,
) -> Result<(Vec<Applied>, variants::Selection), String> {
    // Variant selectors may read common-step completion, but never their own variant's
    // completion. Seed only common placement so old stored steps cannot select a candidate.
    let variant_steps: BTreeSet<&str> = definition
        .variants
        .iter()
        .flat_map(|variant| variant.steps.iter().map(String::as_str))
        .collect();
    let order = evaluation_order(definition)?;
    let activated: HashSet<&str> = definition
        .rules
        .iter()
        .filter(|rule| rule.status == RuleStatus::Active && rule.action == Action::Activate)
        .map(|rule| rule.step.as_str())
        .collect();
    let common = project(
        definition,
        step_types,
        records,
        &order,
        &activated,
        |name| !variant_steps.contains(name),
        preserve_placement,
        false,
    );
    let common_excluded = common_exclusions(definition, step_types, &common)?;
    let selected = evaluate_steps_with_selection(
        definition,
        step_types,
        &common,
        None,
        true,
        Some(&common_excluded),
    )?
    .selection;
    let projected = project(
        definition,
        step_types,
        records,
        &order,
        &activated,
        |name| selected.asks(name),
        preserve_placement,
        preserve_placement,
    );
    Ok((projected, selected))
}

fn measure_with_placement(
    definition: &OperationType,
    step_types: &HashMap<String, StepType>,
    records: &[Applied],
    preserve_placement: bool,
) -> Result<Value, String> {
    let (projected, selected) = projected(definition, step_types, records, preserve_placement)?;
    let mut excluded = inference::Excluded::new();
    let mut departures = Vec::new();
    for (position, record) in projected.iter().enumerate() {
        let Payload::Act { identity, .. } = &record.payload else {
            continue;
        };
        let names = record.payload.act_steps();
        if names.is_empty() {
            departures.push(evidence("unplaced_act", record, None, identity.as_ref()));
            continue;
        }
        // Use the same selection as placement over the records before this act.
        let historical = if preserve_placement && !definition.variants.is_empty() {
            placement::ActPlacement::new(definition, step_types, &projected[..position])?.selection
        } else {
            selected.clone()
        };
        let before = evaluate_steps_with_selection(
            definition,
            step_types,
            &projected[..position],
            Some(&historical),
            true,
            Some(&excluded),
        )?;
        let context = Context {
            state: &before.state,
            evals: &before.evals,
            definition,
            step_types,
        };
        for name in names {
            let Some(step) = definition.steps.iter().find(|step| step.name == name) else {
                continue;
            };
            let Some(step_type) = step_types.get(name) else {
                continue;
            };
            let Some(eval) = before.evals.get(name) else {
                continue;
            };
            let repeats = definition
                .slot(&step_type.by)
                .is_some_and(|slot| slot.repeats);
            let rules = before
                .rules_by_step
                .get(name)
                .map(Vec::as_slice)
                .unwrap_or_default();
            let matching: Vec<_> = eval
                .units
                .iter()
                .filter(|unit| matches_unit(unit, identity.as_ref(), repeats))
                .collect();
            let fallback;
            let units = if matching.is_empty() {
                fallback =
                    acting_unit(&context, rules, name, step_type, identity.as_ref(), repeats);
                vec![&fallback]
            } else {
                matching
            };
            for unit in units {
                if unit.asked != Asked::Yes {
                    excluded
                        .entry(name.to_owned())
                        .or_default()
                        .insert(record.sequence);
                }
                let after: Vec<&str> = eval
                    .effective_after
                    .iter()
                    .filter(|name| {
                        !before
                            .evals
                            .get(name.as_str())
                            .is_some_and(|prior| prior.status == Status::Done)
                    })
                    .map(String::as_str)
                    .collect();
                let inputs = missing_inputs(
                    definition,
                    step_types,
                    &Places::default(),
                    &before.state,
                    step,
                    step_type,
                    unit,
                );
                if !after.is_empty() || !inputs.is_empty() {
                    let mut item =
                        evidence("before_precondition", record, Some(name), identity.as_ref());
                    item["after"] = json!(after);
                    item["inputs"] = json!(inputs);
                    departures.push(item);
                }
                // Measure actual history even when the live unit is not asked or not yet
                // bound. Keep the earlier-effective-completion rule; document holds stay out.
                if unit.act.is_some() {
                    continue;
                }
                for rule in rules.iter().filter(|(_, rule)| rule.action == Action::Hold) {
                    if let Some(UnitBlock::Hold(evidence_rule)) = rule_block(
                        &context,
                        std::slice::from_ref(rule),
                        &[],
                        &step_type.by,
                        unit,
                    ) {
                        let mut item =
                            evidence("done_while_held", record, Some(name), identity.as_ref());
                        item["rule"] = evidence_rule;
                        departures.push(item);
                    }
                }
                let requirements: Vec<_> = definition
                    .requirements
                    .iter()
                    .map(|requirement| {
                        let items = if requirement.per.as_deref() == Some(step_type.by.as_str()) {
                            requirement_items_for_units(
                                &context,
                                requirement,
                                record.observed_us,
                                vec![unit.identity.as_ref()],
                            )
                        } else {
                            requirement_items(&context, requirement, record.observed_us)
                        };
                        (requirement, items)
                    })
                    .collect();
                // A frontier shows its first blocker. A history measure must not hide a
                // requirement behind that hold, or hide later applicable require rules.
                let mut reported_requirements = BTreeSet::new();
                for rule in rules
                    .iter()
                    .filter(|(_, rule)| rule.action == Action::Require)
                {
                    if let Some(UnitBlock::Require(requirement)) = rule_block(
                        &context,
                        std::slice::from_ref(rule),
                        &requirements,
                        &step_type.by,
                        unit,
                    ) {
                        if !reported_requirements.insert(rule.1.requirement.as_deref()) {
                            continue;
                        }
                        let mut item = evidence(
                            "requirement_unmet_when_done",
                            record,
                            Some(name),
                            identity.as_ref(),
                        );
                        item["requirement"] = requirement;
                        departures.push(item);
                    }
                }
            }
        }
    }
    let final_read = evaluate_steps_with_selection(
        definition,
        step_types,
        &projected,
        Some(&selected),
        true,
        Some(&excluded),
    )?;
    for step in &definition.steps {
        let Some(eval) = final_read.evals.get(&step.name) else {
            continue;
        };
        if matches!(eval.status, Status::Done | Status::Bypassed) {
            continue;
        }
        let pending: Vec<&Unit> = eval
            .units
            .iter()
            .filter(|unit| unit.asked == Asked::Yes && unit.act.is_none())
            .collect();
        // A required repeating slot with no binding has no units yet, but still owes the step.
        if pending.is_empty() && eval.status == Status::Held {
            departures.push(json!({"kind":"required_step_missing", "step":step.name}));
        }
        for unit in pending {
            let mut item = json!({"kind":"required_step_missing", "step":step.name});
            if let Some(identity) = &unit.identity {
                item["identity"] = json!(identity);
            }
            departures.push(item);
        }
    }
    Ok(json!({"departures": departures}))
}
