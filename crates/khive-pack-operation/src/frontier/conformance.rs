//! The internal history measure. Candidate placement uses the full selected read; historical
//! checks use the strict prefix before each real act, with that same candidate variant.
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

fn project(
    definition: &OperationType,
    step_types: &HashMap<String, StepType>,
    records: &[Applied],
    asks: impl Fn(&str) -> bool,
) -> Result<Vec<Applied>, String> {
    let order = evaluation_order(definition)?;
    Ok(records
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
                if let Some(placed) = placed {
                    // Persisted placement belongs to the original type. Recompute the entire
                    // list against this candidate, including the active-activate exclusion.
                    *step = None;
                    *steps = match placement::fit_act(definition, step_types, &order, &asks, placed)
                    {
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
        .collect())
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
        (Some(bound), Some(actor)) => bound.reference() == actor.reference(),
    }
}

pub(crate) fn measure(
    definition: &OperationType,
    step_types: &HashMap<String, StepType>,
    records: &[Applied],
) -> Result<Value, String> {
    // Variant selectors may read common-step completion, but never their own variant's
    // completion. Seed only common placement so old stored steps cannot select a candidate.
    let variant_steps: BTreeSet<&str> = definition
        .variants
        .iter()
        .flat_map(|variant| variant.steps.iter().map(String::as_str))
        .collect();
    let common = project(definition, step_types, records, |name| {
        !variant_steps.contains(name)
    })?;
    let selected =
        evaluate_steps_with_selection(definition, step_types, &common, None, true)?.selection;
    let projected = project(definition, step_types, records, |name| selected.asks(name))?;
    let final_read =
        evaluate_steps_with_selection(definition, step_types, &projected, Some(&selected), true)?;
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
        let before = evaluate_steps_with_selection(
            definition,
            step_types,
            &projected[..position],
            Some(&selected),
            true,
        )?;
        let context = Context {
            state: &before.state,
            evals: &before.evals,
            definition,
            step_types,
        };
        let requirements: Vec<_> = definition
            .requirements
            .iter()
            .map(|requirement| {
                (
                    requirement,
                    requirement_items(&context, requirement, record.observed_us),
                )
            })
            .collect();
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
            for unit in eval.units.iter().filter(|unit| {
                unit.asked == Asked::Yes && matches_unit(unit, identity.as_ref(), repeats)
            }) {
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
                // A6 holds/require rules affect an asked, bound unit with no earlier effective
                // completion. The act still counts. Document requiring lines never enter here.
                if unit.act.is_some() || !matches!(eval.status, Status::Owed | Status::Blocked) {
                    continue;
                }
                if let Some(UnitBlock::Hold(rule)) =
                    rule_block(&context, rules, &[], &step_type.by, unit)
                {
                    let mut item =
                        evidence("done_while_held", record, Some(name), identity.as_ref());
                    item["rule"] = rule;
                    departures.push(item);
                }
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
