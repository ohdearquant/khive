//! The system carrying an act is declared by its step type, never by an act record.

use super::{unit_supplier, HashMap, State, StepType, Value};

pub(super) fn carrier(step_type: &StepType, state: &State) -> Option<Value> {
    let slot = step_type.via.as_deref()?;
    let identity = state
        .bindings
        .get(slot)
        .and_then(|identities| identities.first());
    Some(unit_supplier(slot, identity))
}

pub(super) fn annotate_items(
    step_types: &HashMap<String, StepType>,
    state: &State,
    items: &mut [Value],
) {
    for item in items {
        if !matches!(
            item["kind"].as_str(),
            Some("act_owed" | "act_blocked" | "input_missing")
        ) {
            continue;
        }
        let Some(step_type) = item["step"].as_str().and_then(|name| step_types.get(name)) else {
            continue;
        };
        if let Some(via) = carrier(step_type, state) {
            item["via"] = via;
        }
    }
}
