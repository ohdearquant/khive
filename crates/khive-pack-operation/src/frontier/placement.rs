use std::collections::HashMap;

use crate::definition::{Action, OperationType, Rule, RuleStatus, StepType};

use super::{evaluation_order, variants, Applied, Placed, Placement, State};

/// The placement read shared by the fresh acts of one record call. Variant selection reads
/// only records already held; a variant-bearing type refuses multiple fresh acts before this
/// is built. On a type without variants, earlier acts do not change its fitting step set.
pub(crate) struct ActPlacement<'a> {
    definition: &'a OperationType,
    step_types: &'a HashMap<String, StepType>,
    order: Vec<String>,
    rules_by_step: HashMap<&'a str, Vec<(usize, &'a Rule)>>,
    pub(super) selection: variants::Selection,
}

impl<'a> ActPlacement<'a> {
    pub(crate) fn new(
        definition: &'a OperationType,
        step_types: &'a HashMap<String, StepType>,
        records: &[Applied],
    ) -> Result<Self, String> {
        let state = State::apply(records, &definition.reopens);
        let order = evaluation_order(definition)?;
        let mut rules_by_step: HashMap<&str, Vec<(usize, &Rule)>> = HashMap::new();
        for (index, rule) in definition.rules.iter().enumerate() {
            if rule.status == RuleStatus::Active {
                rules_by_step
                    .entry(&rule.step)
                    .or_default()
                    .push((index, rule));
            }
        }
        let selection = variants::select(
            definition,
            step_types,
            &state,
            records,
            &rules_by_step,
            &order,
        )?;
        Ok(Self {
            definition,
            step_types,
            order,
            rules_by_step,
            selection,
        })
    }

    pub(crate) fn place(&self, placed: &Placed) -> Placement {
        let Self {
            definition,
            step_types,
            order,
            rules_by_step,
            selection,
        } = self;
        fit_act(
            definition,
            step_types,
            order,
            |name| selection.asks(name),
            |name| {
                rules_by_step.get(name).is_some_and(|rules| {
                    rules
                        .iter()
                        .any(|(_, rule)| rule.action == Action::Activate)
                })
            },
            placed,
        )
    }
}

/// Apply the same fit decision to the live selection or to a candidate's conformance read.
pub(super) fn fit_act(
    definition: &OperationType,
    step_types: &HashMap<String, StepType>,
    order: &[String],
    asks: impl Fn(&str) -> bool,
    activated: impl Fn(&str) -> bool,
    placed: &Placed,
) -> Placement {
    let fitting: Vec<&String> = order
        .iter()
        .filter(|name| asks(name))
        .filter(|name| {
            step_types.get(name.as_str()).is_some_and(|step_type| {
                step_type.act == placed.act_type
                    && match (&placed.by, &placed.role) {
                        (Some(by), _) => step_type.by == *by,
                        (None, Some(role)) => definition
                            .slot(&step_type.by)
                            .is_some_and(|slot| slot.role.as_ref() == Some(role)),
                        (None, None) => false,
                    }
            })
        })
        .collect();
    if fitting.is_empty() {
        return Placement::Unplaced;
    }
    let unconditioned: Vec<String> = fitting
        .iter()
        .filter(|name| !activated(name))
        .map(|name| (*name).clone())
        .collect();
    if unconditioned.is_empty() {
        return Placement::Ambiguous(fitting.into_iter().cloned().collect());
    }
    Placement::On(unconditioned)
}
