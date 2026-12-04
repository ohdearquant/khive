use std::collections::HashMap;

use serde_json::{json, Value};

use crate::definition::{OperationType, StepType};

pub(super) fn annotate(
    definition: &OperationType,
    step_types: &HashMap<String, StepType>,
    items: &mut [Value],
) -> Option<usize> {
    if definition.gap_codes.is_empty() && step_types.values().all(|step| step.gap_codes.is_empty())
    {
        return None;
    }
    let mut uncoded = 0;
    for item in items {
        if let Some(nested) = item
            .get_mut("required_by")
            .and_then(|required| required.get_mut("items"))
            .and_then(Value::as_array_mut)
        {
            // These are copies of the requirement items counted at the top level.
            annotate(definition, step_types, nested);
        }
        let matched = match item["kind"].as_str() {
            Some("input_missing") => item["step"]
                .as_str()
                .and_then(|step| step_types.get(step))
                .and_then(|step| {
                    // A supply may rename the sought field; the selector names the input.
                    let field = item.get("as").unwrap_or(&item["field"]).as_str();
                    step.gap_codes.iter().find(|gap| {
                        Some(gap.field.as_str()) == field
                            && gap.slot.as_deref() == item["slot"].as_str()
                    })
                })
                .map(|gap| (&gap.code, &gap.party)),
            Some(kind @ ("requirement_unknown" | "requirement_unmet" | "fact_stale")) => {
                let state = match kind {
                    "requirement_unknown" => "unknown",
                    "requirement_unmet" => "unmet",
                    _ => "stale",
                };
                definition
                    .gap_codes
                    .iter()
                    .find(|gap| {
                        Some(gap.requirement.as_str()) == item["requirement"].as_str()
                            && gap.state == state
                    })
                    .map(|gap| (&gap.code, &gap.party))
            }
            _ => continue,
        };
        item["gap"] = match matched {
            Some((code, party)) => json!({"code": code, "party": party}),
            None => {
                uncoded += 1;
                Value::Null
            }
        };
    }
    Some(uncoded)
}
