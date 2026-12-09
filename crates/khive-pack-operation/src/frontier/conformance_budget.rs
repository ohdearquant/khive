//! Finite replay amplification for the staged internal measure, not a public verb option.

use super::{Applied, OperationType, Payload};

const MAX_WORK: usize = 1_000_000;

fn bounded(work: Option<usize>) -> Result<(), String> {
    if work.is_some_and(|work| work <= MAX_WORK) {
        Ok(())
    } else {
        Err(format!(
            "conformance work limit exceeded: at most {MAX_WORK} estimated replay work"
        ))
    }
}

/// Two full evaluations (common selection and final completion), then one strict prefix per
/// real act, plus a common-history prefix pass when variants need selection and another for
/// recorded placement selection. Weight by steps, rules, requirements and expanded condition
/// leaves. Checked arithmetic and a preflight refusal ensure no partial report or silent history
/// truncation.
pub(crate) fn check_work(
    definition: &OperationType,
    records: &[Applied],
    preserve_placement: bool,
) -> Result<(), String> {
    let leaves = definition
        .rules
        .iter()
        .flat_map(|rule| rule.when.iter().chain(&rule.unless))
        .chain(
            definition
                .requirements
                .iter()
                .map(|requirement| &requirement.holds),
        )
        .chain(definition.variants.iter().map(|variant| &variant.when))
        .try_fold(0usize, |total, terms| {
            total
                .checked_add(
                    definition
                        .condition_leaves(terms)
                        .take(MAX_WORK + 1)
                        .count(),
                )
                .filter(|leaves| *leaves <= MAX_WORK)
        });
    let weight = 1usize
        .checked_add(definition.steps.len())
        .and_then(|n| n.checked_add(definition.rules.len()))
        .and_then(|n| n.checked_add(definition.requirements.len()))
        .and_then(|n| n.checked_add(leaves?));
    let visits = records
        .iter()
        .enumerate()
        .filter(|(_, record)| matches!(record.payload, Payload::Act { .. }))
        .fold(records.len().checked_mul(2), |total, (position, _)| {
            let passes = if definition.variants.is_empty() {
                1
            } else if preserve_placement {
                3
            } else {
                2
            };
            total.and_then(|total| total.checked_add(position.checked_mul(passes)?))
        });
    bounded(visits.and_then(|visits| visits.checked_mul(weight?)))
}

#[cfg(test)]
#[path = "conformance_budget_tests.rs"]
mod tests;
