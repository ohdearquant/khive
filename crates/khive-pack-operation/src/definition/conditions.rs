//! Named conjunctions (ADR-222 A5.1). The stored terms keep references; only readers follow them.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{check_name, Governing, OperationType, Refusal, Scope, Term};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Condition {
    pub name: String,
    pub holds: Vec<Term>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ConditionInput {
    name: String,
    holds: Value,
    note: Option<String>,
}

pub(super) fn parse_conditions(
    type_id: &str,
    inputs: &[ConditionInput],
) -> Result<Vec<Condition>, Refusal> {
    let mut seen = BTreeSet::new();
    inputs
        .iter()
        .map(|input| {
            check_name("condition", &input.name)?;
            if !seen.insert(&input.name) {
                return Err(Refusal::new(
                    "duplicate_condition",
                    format!("{type_id}: condition {} is declared twice", input.name),
                ));
            }
            let holds: Vec<Term> =
                serde_json::from_value(input.holds.clone()).map_err(|error| {
                    Refusal::new(
                        "invalid_term",
                        format!(
                            "{type_id}: condition {} holds one conjunction of terms: {error}",
                            input.name
                        ),
                    )
                })?;
            if holds.is_empty() {
                return Err(Refusal::new(
                    "invalid_term",
                    format!("{type_id}: condition {} holds no term", input.name),
                ));
            }
            Ok(Condition {
                name: input.name.clone(),
                holds,
                note: input.note.clone(),
            })
        })
        .collect()
}

impl Term {
    fn condition_name(&self) -> Option<&str> {
        match self {
            Self::Condition { name } => Some(name),
            _ => None,
        }
    }

    pub(super) fn subject_slot(&self) -> Option<&str> {
        match self {
            Self::Fact(term) => term.slot.as_deref(),
            Self::Check(term) => term.slot.as_deref(),
            Self::Observation(term) => term.slot.as_deref(),
            // A slot term reads whether the slot has any binding, not one identity of it.
            Self::Step(_) | Self::Condition { .. } | Self::Slot(_) => None,
        }
    }

    pub(super) fn producer_slot(&self) -> Option<&str> {
        match self {
            Self::Observation(term) => term.by.as_deref(),
            _ => None,
        }
    }
}

/// First occurrence of each named conjunction in authored order. Following a shared condition
/// again would read the same leaves with the same as-of time and subject.
pub(super) fn condition_leaves<'a>(
    terms: &'a [Term],
    lookup: impl Fn(&str) -> Option<&'a Condition> + 'a,
) -> impl Iterator<Item = &'a Term> + 'a {
    let mut current = terms.iter();
    let mut parents = Vec::new();
    let mut seen = BTreeSet::new();
    std::iter::from_fn(move || loop {
        match current.next() {
            Some(term @ Term::Condition { name }) => {
                let Some(condition) = lookup(name) else {
                    return Some(term);
                };
                if seen.insert(name.as_str()) {
                    parents.push(std::mem::replace(&mut current, condition.holds.iter()));
                }
            }
            Some(term) => return Some(term),
            None => current = parents.pop()?,
        }
    })
}

impl OperationType {
    pub(crate) fn condition(&self, name: &str) -> Option<&Condition> {
        self.conditions
            .iter()
            .find(|condition| condition.name == name)
    }

    pub(crate) fn condition_leaves<'a>(
        &'a self,
        terms: &'a [Term],
    ) -> impl Iterator<Item = &'a Term> + 'a {
        condition_leaves(terms, move |name| self.condition(name))
    }

    /// Admission permits at most one repeating slot in the whole named conjunction.
    pub(crate) fn condition_repeating_slot<'a>(
        &'a self,
        condition: &'a Condition,
    ) -> Option<&'a str> {
        self.condition_leaves(&condition.holds)
            .flat_map(|term| term.subject_slot().into_iter().chain(term.producer_slot()))
            .find(|name| self.slot(name).is_some_and(|slot| slot.repeats))
    }
}

impl<'a> Scope<'a> {
    pub(super) fn check_condition_use(
        &self,
        name: &str,
        governing: Governing<'_>,
    ) -> Result<(), Refusal> {
        check_name("condition", name)?;
        if !self.conditions.contains_key(name) {
            return Err(Refusal::new(
                "unknown_condition",
                format!(
                    "{}: term names condition {name}, which the type does not declare",
                    self.type_id
                ),
            ));
        }
        let Some(&slot) = self.condition_slots.get(name) else {
            return Ok(());
        };
        if governing.asked_of() == Some(slot) {
            return Ok(());
        }
        let place = match governing {
            Governing::Condition => return Ok(()), // Inferred bottom-up with all its other terms.
            Governing::Variant { name } => format!("variant {name}"),
            Governing::Step { name, .. } => format!("rule on step {name}"),
            Governing::Requirement { name, .. } => format!("requirement {name}"),
        };
        Err(Refusal::new("fact_term_outside_expansion", format!("{}: {place} uses condition {name}, which reads repeating slot {slot}, outside the slot this use is asked per", self.type_id)))
    }

    fn repeating_slot(&self, condition: &'a Condition) -> Result<Option<&'a str>, Refusal> {
        let mut slots = condition.holds.iter().flat_map(|term| {
            let slots = match term {
                Term::Condition { name } => {
                    [self.condition_slots.get(name.as_str()).copied(), None]
                }
                other => [other.subject_slot(), other.producer_slot()],
            };
            slots
                .into_iter()
                .flatten()
                .filter(move |name| self.slots.get(name).is_some_and(|slot| slot.repeats))
        });
        let Some(first) = slots.next() else {
            return Ok(None);
        };
        if let Some(other) = slots.find(|slot| *slot != first) {
            return Err(Refusal::new(
                "fact_term_outside_expansion",
                format!(
                    "{}: condition {} reads repeating slots {first} and {other}",
                    self.type_id, condition.name
                ),
            ));
        }
        Ok(Some(first))
    }

    /// Validate direct terms first. Then walk each named dependency before its users and retain
    /// its repeating slot. The explicit stack handles long chains, and a shared child is visited once.
    pub(super) fn check_conditions(&mut self, conditions: &'a [Condition]) -> Result<(), Refusal> {
        for condition in conditions {
            for term in &condition.holds {
                self.check_term(Governing::Condition, term)?;
            }
        }
        let mut done = BTreeSet::new();
        for root in conditions {
            if done.contains(root.name.as_str()) {
                continue;
            }
            let mut path = vec![(root, root.holds.iter())];
            let mut open = BTreeSet::from([root.name.as_str()]);
            while let Some((current, terms)) = path.last_mut() {
                let current = *current;
                if let Some(name) = terms.find_map(Term::condition_name) {
                    if done.contains(name) {
                        continue;
                    }
                    if !open.insert(name) {
                        let cycle = path
                            .iter()
                            .map(|(node, _)| node.name.as_str())
                            .skip_while(|node| *node != name)
                            .chain(std::iter::once(name))
                            .collect::<Vec<_>>()
                            .join(" -> ");
                        return Err(Refusal::new(
                            "condition_cycle",
                            format!(
                                "{}: conditions name each other in a cycle: {cycle}",
                                self.type_id
                            ),
                        ));
                    }
                    let next = self.conditions[name];
                    path.push((next, next.holds.iter()));
                } else {
                    let name = current.name.as_str();
                    if let Some(slot) = self.repeating_slot(current)? {
                        self.condition_slots.insert(name, slot);
                    }
                    open.remove(name);
                    done.insert(name);
                    path.pop();
                }
            }
        }
        Ok(())
    }
}

/// Requirements and variant selectors resolve every Forms field they read, including named
/// conjuncts. Rule-only conditions retain their independent fact vocabulary.
pub(super) fn required_condition_indices(operation: &Value) -> BTreeSet<usize> {
    fn references(item: &Value) -> impl Iterator<Item = &str> {
        item.get("holds")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|term| term.get("condition")?.get("name")?.as_str())
    }
    let mut found = BTreeSet::new();
    let Some(conditions) = operation.get("conditions").and_then(Value::as_array) else {
        return found;
    };
    let by_name: BTreeMap<_, _> = conditions
        .iter()
        .enumerate()
        .filter_map(|(index, condition)| Some((condition.get("name")?.as_str()?, index)))
        .collect();
    let mut pending: Vec<_> = operation
        .get("requirements")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .flat_map(references)
        .collect();
    pending.extend(
        operation
            .get("variants")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|variant| variant.get("when").and_then(Value::as_array))
            .flatten()
            .filter_map(|term| term.get("condition")?.get("name")?.as_str()),
    );
    while let Some(name) = pending.pop() {
        if let Some(&index) = by_name.get(name) {
            if found.insert(index) {
                pending.extend(references(&conditions[index]));
            }
        }
    }
    found
}
