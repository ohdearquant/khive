//! `operation.replay` (ADR-222 sections 10 and 12, A38.1 to A38.3): what a label is, which terms
//! may not read it, and how the label at a moment is compared with the frontier as of its time.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{json, Value};

use crate::definition::{Action, OperationType, Refusal, Term};

/// The label result that says nothing is owed (A38.1).
pub(crate) const NOTHING_OWED: &str = "none";

/// The results of the label check, each a slot of the version or `none` (A38.1). Refused as
/// `label_not_check` when the version declares no check of that name, and as
/// `label_result_not_slot` when a result names neither.
pub(crate) fn label_results(
    definition: &OperationType,
    label: &str,
) -> Result<BTreeSet<String>, Refusal> {
    let Some(check) = definition.checks.iter().find(|check| check.name == label) else {
        return Err(Refusal::new(
            "label_not_check",
            format!(
                "{} version {} declares no check {label}",
                definition.id, definition.version
            ),
        ));
    };
    let slots: BTreeSet<&str> = definition
        .slots
        .iter()
        .map(|slot| slot.name.as_str())
        .collect();
    for result in &check.results {
        if result != NOTHING_OWED && !slots.contains(result.as_str()) {
            return Err(Refusal::new(
                "label_result_not_slot",
                format!(
                    "check {label} of {} version {} gives {result}, which is not a slot of the version and not {NOTHING_OWED}",
                    definition.id, definition.version
                ),
            ));
        }
    }
    Ok(check.results.iter().cloned().collect())
}

/// Refuse a version any of whose predicates reads the label (A38.3): a check term naming the
/// label check, or an observation term whose word is one of its results, in a rule's `when` or
/// `unless` (a step's `activated_by` and `unless` are its activate and skip rules), a
/// requirement's `holds`, a variant's `when` or a named condition.
pub(crate) fn check_label_unread(
    definition: &OperationType,
    label: &str,
    results: &BTreeSet<String>,
) -> Result<(), Refusal> {
    let reads = |term: &Term| match term {
        Term::Check(check) => check.name == label,
        Term::Observation(observation) => results.contains(&observation.word),
        _ => false,
    };
    let refuse = |term: &Term, place: String| {
        Refusal::new(
            "label_in_predicate",
            format!(
                "{} version {}: {place} reads the label {label} through the term {}",
                definition.id,
                definition.version,
                serde_json::to_string(term).unwrap_or_default()
            ),
        )
    };
    for rule in &definition.rules {
        for (part, alternatives) in [("when", &rule.when), ("unless", &rule.unless)] {
            if let Some(term) = alternatives.iter().flatten().find(|term| reads(term)) {
                return Err(refuse(
                    term,
                    format!(
                        "the {} rule of step {}, in {part},",
                        action_word(rule.action),
                        rule.step
                    ),
                ));
            }
        }
    }
    for requirement in &definition.requirements {
        if let Some(term) = requirement.holds.iter().find(|term| reads(term)) {
            return Err(refuse(
                term,
                format!("requirement {}, in holds,", requirement.name),
            ));
        }
    }
    for variant in &definition.variants {
        if let Some(term) = variant.when.iter().find(|term| reads(term)) {
            return Err(refuse(term, format!("variant {}, in when,", variant.name)));
        }
    }
    for condition in &definition.conditions {
        if let Some(term) = condition.holds.iter().find(|term| reads(term)) {
            return Err(refuse(term, format!("condition {}", condition.name)));
        }
    }
    Ok(())
}

fn action_word(action: Action) -> &'static str {
    match action {
        Action::Activate => "activate",
        Action::Skip => "skip",
        Action::Hold => "hold",
        Action::Require => "require",
    }
}

/// What a frontier owes (A38.2): the `by` slot of every `act_owed` item, and the `via` slot of
/// those that name one.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Owed {
    pub by: BTreeSet<String>,
    pub via: BTreeSet<String>,
}

impl Owed {
    pub fn of(view: &Value) -> Self {
        let mut owed = Self::default();
        for item in view["items"].as_array().into_iter().flatten() {
            if item["kind"] != "act_owed" {
                continue;
            }
            if let Some(by) = item["by"].as_str() {
                owed.by.insert(by.to_owned());
            }
            if let Some(via) = item["via"]["slot"].as_str() {
                owed.via.insert(via.to_owned());
            }
        }
        owed
    }
}

/// The moments of a replay counted per label value, with the misses grouped by the label and
/// the owed set (A38.2).
#[derive(Debug, Default)]
pub(crate) struct LabelTally {
    labels: BTreeMap<String, Counted>,
    misses: BTreeMap<(String, Vec<String>), usize>,
}

#[derive(Debug, Default, Clone, Copy)]
struct Counted {
    moments: usize,
    agreed: usize,
    agreed_exactly: usize,
}

impl LabelTally {
    /// One moment: a label that names a slot agrees when that slot owes an act or carries one
    /// (`via`), and agrees exactly when it alone owes; `none` agrees, exactly, when nothing is
    /// owed. A moment that does not agree is a miss.
    pub fn add(&mut self, label: &str, owed: &Owed) {
        let (agrees, exactly) = if label == NOTHING_OWED {
            (owed.by.is_empty(), owed.by.is_empty())
        } else {
            (
                owed.by.contains(label) || owed.via.contains(label),
                owed.by.len() == 1 && owed.by.contains(label),
            )
        };
        let counted = self.labels.entry(label.to_owned()).or_default();
        counted.moments += 1;
        counted.agreed += usize::from(agrees);
        counted.agreed_exactly += usize::from(exactly);
        if !agrees {
            *self
                .misses
                .entry((label.to_owned(), owed.by.iter().cloned().collect()))
                .or_default() += 1;
        }
    }

    /// The counts: totals, each label value in order with its counts, and the misses, the
    /// largest first, then by label and owed set.
    pub fn counts(&self) -> Value {
        let total = self
            .labels
            .values()
            .fold(Counted::default(), |sum, counted| Counted {
                moments: sum.moments + counted.moments,
                agreed: sum.agreed + counted.agreed,
                agreed_exactly: sum.agreed_exactly + counted.agreed_exactly,
            });
        let labels: Vec<Value> = self
            .labels
            .iter()
            .map(|(label, counted)| {
                json!({
                    "label": label,
                    "moments": counted.moments,
                    "agreed": counted.agreed,
                    "agreed_exactly": counted.agreed_exactly,
                })
            })
            .collect();
        let mut misses: Vec<(&(String, Vec<String>), &usize)> = self.misses.iter().collect();
        misses.sort_by(|left, right| right.1.cmp(left.1).then_with(|| left.0.cmp(right.0)));
        let misses: Vec<Value> = misses
            .into_iter()
            .map(|((label, owed), count)| json!({"label": label, "owed": owed, "count": count}))
            .collect();
        json!({
            "moments": total.moments,
            "agreed": total.agreed,
            "agreed_exactly": total.agreed_exactly,
            "labels": labels,
            "misses": misses,
        })
    }
}

#[cfg(test)]
#[path = "replay_tests.rs"]
mod tests;
