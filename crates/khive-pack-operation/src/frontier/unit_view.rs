//! Public unit evidence follows the evaluator's section-9 binding and act order.

use super::{json, Asked, Serialize, Unit, Value};

#[derive(Default, Serialize)]
pub(super) struct Counts {
    recorded: usize,
    inferred: usize,
}

pub(super) fn rows(units: &[Unit], carrier: Option<&Value>, counts: &mut Counts) -> Vec<Value> {
    units
        .iter()
        .map(|unit| {
            let asked = unit.asked == Asked::Yes;
            let mut row = json!({"asked": asked});
            if let Some(identity) = &unit.identity {
                row["identity"] = json!(identity);
            }
            if let Some(carrier) = carrier {
                row["via"] = carrier.clone();
            }
            if let Some(sequence) = unit.act.filter(|_| asked) {
                if let Some(evidence) = &unit.inferred {
                    row["basis"] = json!("inferred");
                    let mut source = json!({"step":evidence.step,"sequence":evidence.sequence});
                    if let Some(identity) = &evidence.identity {
                        source["identity"] = json!(identity);
                    }
                    row["inferred_from"] = source;
                    counts.inferred += 1;
                } else {
                    row["basis"] = json!("recorded");
                    row["sequence"] = json!(sequence);
                    counts.recorded += 1;
                }
            }
            row
        })
        .collect()
}
