//! A3.6's shared fit rule. Selection is supplied by the caller's read.

use super::*;

pub(super) fn fit_act(
    definition: &OperationType,
    step_types: &HashMap<String, StepType>,
    order: &[String],
    asks: impl Fn(&str) -> bool,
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
    let activated = |name: &str| {
        definition.rules.iter().any(|rule| {
            rule.status == RuleStatus::Active
                && rule.step == name
                && rule.action == Action::Activate
        })
    };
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
