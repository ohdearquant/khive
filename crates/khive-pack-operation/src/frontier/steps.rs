use super::*;

/// Evaluate one step using the same completion and rule semantics for selectors and the frontier.
#[allow(clippy::too_many_arguments)]
pub(super) fn evaluate_step(
    definition: &OperationType,
    step_types: &HashMap<String, StepType>,
    state: &State,
    rules_by_step: &HashMap<&str, Vec<(usize, &Rule)>>,
    evals: &mut HashMap<String, StepEval>,
    name: &str,
    selection: &variants::Selection,
    inference: &inference::Index,
) -> Result<(), String> {
    let step = definition
        .steps
        .iter()
        .find(|step| step.name == name)
        .ok_or_else(|| format!("step {name} is missing from its type"))?;
    let step_type = step_types
        .get(name)
        .ok_or_else(|| format!("step type for {name} is missing"))?;
    let slot = definition
        .slot(&step_type.by)
        .ok_or_else(|| format!("step {name} is by undeclared slot {}", step_type.by))?;
    let bound = state
        .bindings
        .get(&step_type.by)
        .cloned()
        .unwrap_or_default();
    let unbound = bound.is_empty();
    let identities: Vec<Option<Identity>> = if slot.repeats {
        bound.into_iter().map(Some).collect()
    } else {
        vec![bound.into_iter().next()]
    };
    let rules = rules_by_step
        .get(name)
        .map(Vec::as_slice)
        .unwrap_or_default();
    let has_activate = rules
        .iter()
        .any(|(_, rule)| rule.action == Action::Activate);
    let context = Context {
        state,
        evals,
        definition,
        step_types,
    };
    let units: Vec<Unit> = identities
        .into_iter()
        .map(|identity| {
            let fires =
                |rule: &Rule| context.firing_alternative(rule, &step_type.by, identity.as_ref());
            let skipped = rules
                .iter()
                .filter(|(_, rule)| rule.action == Action::Skip)
                .find_map(|(index, rule)| fires(rule).map(|alternative| (*index, alternative)));
            let (asked, activation) = if let Some((rule, alternative)) = skipped {
                (Asked::Skipped { rule, alternative }, None)
            } else if !has_activate {
                (Asked::Yes, None)
            } else if let Some((rule, alternative)) = rules
                .iter()
                .filter(|(_, rule)| rule.action == Action::Activate)
                .find_map(|(_, rule)| fires(rule).map(|alternative| (*rule, alternative)))
            {
                (
                    Asked::Yes,
                    Some(context.rule_evidence(
                        rule,
                        alternative,
                        &step_type.by,
                        identity.as_ref(),
                    )),
                )
            } else {
                (Asked::NotActivated, None)
            };
            let reference = identity.as_ref().map(Identity::reference);
            let act = state
                .unit_act(name, reference.as_deref(), slot.repeats)
                .map(|act| act.sequence);
            let inferred = if act.is_none() && asked == Asked::Yes {
                inference.for_unit(name, &step_type.by, reference.as_deref(), slot.repeats)
            } else {
                None
            };
            let act = act.or_else(|| inferred.as_ref().map(|evidence| evidence.sequence));
            Unit {
                identity,
                asked,
                act,
                inferred,
                activation,
            }
        })
        .collect();
    let asked: Vec<&Unit> = units
        .iter()
        .filter(|unit| unit.asked == Asked::Yes)
        .collect();
    let is_done = match step_type.quantifier {
        Some(Quantifier::AllOf) => !asked.is_empty() && asked.iter().all(|unit| unit.act.is_some()),
        Some(Quantifier::AtLeastOne) | None => asked.iter().any(|unit| unit.act.is_some()),
    };
    // Derived predecessors (ADR-222 A2.3) hold a step back as `after` does, and a
    // bypassed one passes its own predecessors on in the same way.
    let mut effective_after: Vec<String> = Vec::new();
    for after in step.after.iter().chain(step.derived_after.iter()) {
        if !selection.asks(after) {
            if selection.name.is_none() && !effective_after.contains(after) {
                effective_after.push(after.clone());
            }
            continue;
        }
        let Some(prior) = evals.get(after) else {
            return Err(format!("step {name} comes after unplaced step {after}"));
        };
        let inherited: Vec<String> = if prior.status == Status::Bypassed {
            prior.effective_after.clone()
        } else {
            vec![after.clone()]
        };
        for name in inherited {
            if !effective_after.contains(&name) {
                effective_after.push(name);
            }
        }
    }
    let ready = effective_after.iter().all(|after| {
        evals
            .get(after)
            .is_some_and(|prior| prior.status == Status::Done)
    });
    let optional_unbound = unbound && !slot.required && !is_done;
    let status = if is_done {
        Status::Done
    } else if optional_unbound || (!units.is_empty() && asked.is_empty()) {
        Status::Bypassed
    } else if unbound {
        Status::Held
    } else if ready {
        Status::Owed
    } else {
        Status::Blocked
    };
    evals.insert(
        name.to_owned(),
        StepEval {
            status,
            units,
            effective_after,
            optional_unbound,
        },
    );
    Ok(())
}
