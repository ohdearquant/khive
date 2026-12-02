//! The frontier: what an operation owes now, read from its records and its pinned type.
//!
//! A step is asked of each identity in its `by` slot when that slot repeats, and once
//! otherwise. Rules decide per identity: a skip rule that holds skips it, and when a step has
//! activate rules, an identity none of them holds for is not asked. Hold and require rules can
//! block an asked unit that has not acted. A step nobody is asked is bypassed, and a step after
//! it waits on what the bypassed step waited on. A step is done
//! when every asked identity acted (`all_of`), when one did (`at_least_one`), or, for a slot
//! of one identity, when an act naming no identity or the identity bound there is recorded.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::definition::{
    parse_max_age, Action, Condition, FactField, OperationType, ProducedClass, Quantifier,
    Requirement, Rule, RuleStatus, StepRef, StepType, Term, TypeRequirement,
};

/// Who or what fills a slot. Two identities are the same when kind and key are.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Identity {
    pub kind: String,
    pub key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entity_id: Option<String>,
}

impl Identity {
    pub fn reference(&self) -> String {
        format!("{}:{}", self.kind, self.key)
    }
}

/// A recorded item, as stored.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum Payload {
    Binding {
        slot: String,
        identity: Identity,
    },
    Fact {
        field: String,
        value: Value,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        identity: Option<Identity>,
    },
    Act {
        step: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        identity: Option<Identity>,
    },
    /// A dated statement by `producer` that a status word holds, about the operation or about
    /// `identity`; with `check`, a result of that check (ADR-222 A3.1).
    Observation {
        word: String,
        producer: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        identity: Option<Identity>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        check: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        text: Option<String>,
    },
    /// A document instance (ADR-222 A8.2): its type, where its bytes live and their digest,
    /// and who issued it on what date as the caller states it. The pack never holds the bytes.
    Document {
        document_type: String,
        reference: String,
        digest: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        issued_by: Option<Identity>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        issued_on: Option<String>,
    },
}

impl Payload {
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Binding { .. } => "binding",
            Self::Fact { .. } => "fact",
            Self::Act { .. } => "act",
            Self::Observation { .. } => "observation",
            Self::Document { .. } => "document",
        }
    }
}

/// A record as the frontier reads it: its sequence, its observed time and its payload. The
/// caller passes the records cut to the as-of time and in section 9's order under the read's
/// basis, so a record's place in the list is its order.
pub(crate) struct Applied {
    pub sequence: i64,
    pub observed_us: i64,
    /// The caller key the item was recorded under.
    pub key: String,
    /// The actor whose call wrote the record, or none for a record written before actors were
    /// kept (ADR-222 A11.1).
    pub recorded_by: Option<String>,
    pub payload: Payload,
}

/// One requiring line of a form revision (ADR-223 section 3), as the forms pack lists it on a
/// document type node: the line takes a document of `document_type`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RequiringLine {
    pub form: String,
    pub revision: String,
    /// The line's id in the forms pack, which tells apart two lines of one revision that share
    /// a label and a document type.
    pub line: String,
    pub item: String,
    pub document_type: String,
    pub necessity: Option<String>,
    /// The group of a `one_of` line.
    pub group: Option<String>,
}

/// What the frontier reads of the forms pack for `document_missing` (ADR-222 A8.3): the
/// requiring lines of each document type its steps name, and the issuer class of each
/// document type those lines require.
#[derive(Debug, Default)]
pub(crate) struct Requiring {
    pub lines: HashMap<String, Vec<RequiringLine>>,
    pub issuer_classes: HashMap<String, Option<String>>,
    /// One `forms.check` reply per form revision of those document types (ADR-222 A12.1).
    pub checks: Vec<FormCheck>,
    /// The place of each requiring line in its revision's outline, keyed by form, revision and
    /// line, for the revisions checked: the printed order of a `one_of` group (A13.2).
    pub printed: HashMap<(String, String, String), usize>,
}

impl Requiring {
    /// A line's place in its revision's outline; a line of a revision not checked sorts last.
    fn printed_place(&self, line: &RequiringLine) -> usize {
        self.printed
            .get(&(line.form.clone(), line.revision.clone(), line.line.clone()))
            .copied()
            .unwrap_or(usize::MAX)
    }
}

/// One form revision the frontier checks (ADR-222 A12.1), as the operation pack read it: the
/// document types of the steps that lead to it, the slot each subject it declares resolves to
/// (none for a subject that resolves to no slot or is undecided), how many rows each subject
/// repeats, its printed items by id with each one's place in printed order, and the parts of its
/// `forms.check` reply the frontier reads: the `missing` and `line_without_field` findings, the
/// `requiring` listing, and the count of asking lines its rules do not ask.
#[derive(Debug, Default, Clone)]
pub(crate) struct FormCheck {
    pub form: String,
    pub revision: String,
    pub document_types: BTreeSet<String>,
    pub slots: Vec<(String, Option<String>)>,
    pub repeats: HashMap<String, u64>,
    pub items: HashMap<String, Value>,
    /// Each printed item's place in the revision's outline, by id.
    pub printed: HashMap<String, usize>,
    pub findings: Vec<Value>,
    pub requiring: Vec<Value>,
    pub not_asked: u64,
}

impl FormCheck {
    /// The slot a subject of the revision resolves to: none when the revision does not declare
    /// it, `Some(None)` when it resolves to no slot or is undecided.
    fn slot_of(&self, subject: &str) -> Option<&Option<String>> {
        let folded = crate::definition::fold(subject);
        self.slots
            .iter()
            .find(|(held, _)| crate::definition::fold(held) == folded)
            .map(|(_, slot)| slot)
    }

    /// How many rows the revision prints for `field` of `subject` in the current state: the
    /// most of any line about the subject asking the field, a line repeating as its own
    /// `repeats` says or else as its subject does. A subject with no line asking the field by
    /// name is read through its lines that print a choice value, and one with neither prints
    /// none.
    pub(crate) fn printed_rows(&self, subject: &str, field: &str) -> u64 {
        let fold = crate::definition::fold;
        let subject_rows = self
            .repeats
            .iter()
            .find(|(held, _)| fold(held) == fold(subject))
            .map(|(_, rows)| *rows);
        let about: Vec<&Value> = self
            .items
            .values()
            .filter(|item| {
                item["about"].as_str().map(fold) == Some(fold(subject))
                    && item["state"].is_null()
                    && item["relation"].as_str() != Some("requires")
            })
            .collect();
        let by_field: Vec<&&Value> = about
            .iter()
            .filter(|item| item["field"].as_str().map(fold) == Some(fold(field)))
            .collect();
        let lines: Vec<&&Value> = if by_field.is_empty() {
            about
                .iter()
                .filter(|item| item.get("value").is_some())
                .collect()
        } else {
            by_field
        };
        lines
            .iter()
            .map(|item| {
                item["repeats"]
                    .as_u64()
                    .or(subject_rows)
                    .unwrap_or(1)
                    .max(1)
            })
            .max()
            .unwrap_or(0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum GroupBy {
    Supplier,
    By,
}

/// The latest value of a fact, with when it was observed and the record that holds it.
struct FactHeld {
    value: Value,
    observed_us: i64,
    sequence: i64,
}

/// One act, and the observation that voided it if one did (A3.3).
struct ActHeld {
    identity: Option<Identity>,
    sequence: i64,
    voided_by: Option<i64>,
}

struct ObservationHeld {
    word: String,
    identity: Option<String>,
    check: Option<String>,
    sequence: i64,
}

/// A `document` record that applies (A8.2): its type, who the caller says issued it, and the
/// actor whose call recorded it (A11.1).
struct DocumentHeld {
    document_type: String,
    sequence: i64,
    issued_by: Option<Identity>,
    recorded_by: Option<String>,
}

#[derive(Default)]
struct State {
    bindings: BTreeMap<String, Vec<Identity>>,
    facts: HashMap<(String, Option<String>), FactHeld>,
    acts: HashMap<String, Vec<ActHeld>>,
    observations: Vec<ObservationHeld>,
    /// The `document` records that apply, in the order they apply (A8.3).
    documents: Vec<DocumentHeld>,
}

impl State {
    /// The act of `step` that a unit holds: the first in the order records apply that no
    /// observation voided and that belongs to the unit. A unit of a repeating slot takes an act
    /// naming its identity; a unit of a slot that does not repeat takes an act naming its
    /// identity or none; a unit with no identity takes any act. The frontier and
    /// `operation.check` both match a unit to its act here.
    fn unit_act(&self, step: &str, unit: Option<&str>, repeats: bool) -> Option<&ActHeld> {
        self.acts
            .get(step)
            .into_iter()
            .flatten()
            .filter(|act| act.voided_by.is_none())
            .find(|act| match (unit, &act.identity) {
                (None, _) => true,
                (Some(unit), Some(acted)) => unit == acted.reference(),
                (Some(_), None) => !repeats,
            })
    }

    /// Apply records in order. An observation whose word reopens steps voids every act of
    /// them applied before it that is not void yet: all of them, or, when it names an
    /// identity, that identity's and those naming none.
    fn apply(records: &[Applied], reopens: &BTreeMap<String, Vec<String>>) -> Self {
        let mut state = Self::default();
        for Applied {
            sequence,
            observed_us,
            recorded_by,
            payload: record,
            ..
        } in records
        {
            match record {
                Payload::Binding { slot, identity } => {
                    let bound = state.bindings.entry(slot.clone()).or_default();
                    if !bound
                        .iter()
                        .any(|held| held.reference() == identity.reference())
                    {
                        bound.push(identity.clone());
                    }
                }
                Payload::Fact {
                    field,
                    value,
                    identity,
                } => {
                    state.facts.insert(
                        (field.clone(), identity.as_ref().map(Identity::reference)),
                        FactHeld {
                            value: value.clone(),
                            observed_us: *observed_us,
                            sequence: *sequence,
                        },
                    );
                }
                Payload::Act { step, identity } => {
                    state.acts.entry(step.clone()).or_default().push(ActHeld {
                        identity: identity.clone(),
                        sequence: *sequence,
                        voided_by: None,
                    });
                }
                Payload::Observation {
                    word,
                    identity,
                    check,
                    ..
                } => {
                    let about = identity.as_ref().map(Identity::reference);
                    for step in reopens.get(word).into_iter().flatten() {
                        for act in state.acts.get_mut(step).into_iter().flatten() {
                            let reached = match (&about, &act.identity) {
                                (None, _) | (_, None) => true,
                                (Some(about), Some(acted)) => *about == acted.reference(),
                            };
                            if reached && act.voided_by.is_none() {
                                act.voided_by = Some(*sequence);
                            }
                        }
                    }
                    state.observations.push(ObservationHeld {
                        word: word.clone(),
                        identity: about,
                        check: check.clone(),
                        sequence: *sequence,
                    });
                }
                Payload::Document {
                    document_type,
                    issued_by,
                    ..
                } => {
                    state.documents.push(DocumentHeld {
                        document_type: document_type.clone(),
                        sequence: *sequence,
                        issued_by: issued_by.clone(),
                        recorded_by: recorded_by.clone(),
                    });
                }
            }
        }
        state
    }

    /// Whether the identity `reference` names is bound to `slot`.
    fn is_bound(&self, slot: &str, reference: &str) -> bool {
        self.bindings
            .get(slot)
            .is_some_and(|bound| bound.iter().any(|held| held.reference() == reference))
    }

    /// The latest result of `check` about `subject`: the last applied observation naming it.
    fn latest_result(&self, check: &str, subject: &Subject) -> Option<&ObservationHeld> {
        self.observations.iter().rev().find(|held| {
            held.check.as_deref() == Some(check) && subject.matches(held.identity.as_deref())
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Asked {
    Yes,
    Skipped { rule: usize, alternative: usize },
    NotActivated,
}

#[derive(Serialize)]
struct Activation {
    rule: Option<String>,
    alternative: usize,
    records: Vec<i64>,
}

struct Unit {
    identity: Option<Identity>,
    asked: Asked,
    act: Option<i64>,
    activation: Option<Activation>,
}

enum UnitBlock {
    Hold(Value),
    Require(Value),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Status {
    Done,
    Owed,
    Blocked,
    Bypassed,
    Held,
}

impl Status {
    fn as_str(self) -> &'static str {
        match self {
            Self::Done => "done",
            Self::Owed => "owed",
            Self::Blocked => "blocked",
            Self::Bypassed => "bypassed",
            Self::Held => "held",
        }
    }
}

struct StepEval {
    status: Status,
    units: Vec<Unit>,
    effective_after: Vec<String>,
    optional_unbound: bool,
}

/// The records applied and every step evaluated: what the frontier and `operation.check` both
/// read.
struct Evaluated<'a> {
    state: State,
    evals: HashMap<String, StepEval>,
    rules_by_step: HashMap<&'a str, Vec<(usize, &'a Rule)>>,
}

/// What a term is about: the operation, an identity bound in a slot, or a slot nothing is
/// bound to.
enum Subject {
    Operation,
    Identity { slot: String, identity: Identity },
    Unbound { slot: String },
}

impl Subject {
    /// Whether a record about `about` (an identity reference, or none for the operation) is
    /// about this subject.
    fn matches(&self, about: Option<&str>) -> bool {
        match self {
            Self::Operation => about.is_none(),
            Self::Identity { identity, .. } => about == Some(identity.reference().as_str()),
            Self::Unbound { .. } => false,
        }
    }

    /// The subject as an item names it: absent for the operation.
    fn about(&self) -> Option<Value> {
        match self {
            Self::Operation => None,
            Self::Identity { slot, identity } => Some(json!({"slot": slot, "identity": identity})),
            Self::Unbound { slot } => Some(json!({"slot": slot})),
        }
    }
}

/// How one term of a requirement stands (A3.2): missing, failing and too old are judged
/// separately.
#[derive(Default)]
struct Judged {
    missing: Option<Value>,
    failing: bool,
    cites: Vec<i64>,
    stale: Option<Value>,
}

struct Context<'a> {
    state: &'a State,
    evals: &'a HashMap<String, StepEval>,
    definition: &'a OperationType,
    step_types: &'a HashMap<String, StepType>,
}

impl Context<'_> {
    /// The subject of a term naming `slot`: the operation without one, the identity being
    /// asked when it is the slot asked per, else the identity bound there.
    fn subject(
        &self,
        slot: &Option<String>,
        asked: Option<&str>,
        unit: Option<&Identity>,
    ) -> Subject {
        let Some(slot) = slot else {
            return Subject::Operation;
        };
        let identity = if asked == Some(slot.as_str()) {
            unit
        } else {
            self.state
                .bindings
                .get(slot)
                .and_then(|bound| bound.first())
        };
        match identity {
            Some(identity) => Subject::Identity {
                slot: slot.clone(),
                identity: identity.clone(),
            },
            None => Subject::Unbound { slot: slot.clone() },
        }
    }

    fn fact(&self, field: &str, subject: &Subject) -> Option<&FactHeld> {
        let about = match subject {
            Subject::Operation => None,
            Subject::Identity { identity, .. } => Some(identity.reference()),
            Subject::Unbound { .. } => return None,
        };
        self.state.facts.get(&(field.to_owned(), about))
    }

    fn fact_passes(fact: &crate::definition::FactTerm, value: Option<&Value>) -> bool {
        if let Some(present) = fact.present {
            value.is_some() == present
        } else if let Some(expected) = &fact.equals {
            value == Some(expected)
        } else if let Some(options) = &fact.one_of {
            value.is_some_and(|value| options.contains(value))
        } else {
            false
        }
    }

    fn holds(&self, term: &Term, asked: Option<&str>, unit: Option<&Identity>) -> bool {
        self.holds_with_records(term, asked, unit, None)
    }

    fn holds_with_records(
        &self,
        term: &Term,
        asked: Option<&str>,
        unit: Option<&Identity>,
        records: Option<&mut Vec<i64>>,
    ) -> bool {
        let record = match term {
            // Named terms are expanded at the conjunction read. An unresolved
            // reference from malformed stored data cannot provide evidence.
            Term::Condition { .. } => return false,
            Term::Step(step) => {
                let completed = self
                    .evals
                    .get(&step.name)
                    .filter(|eval| eval.status == Status::Done);
                if completed.is_some() != step.done {
                    return false;
                }
                if let (Some(eval), Some(records)) = (completed, records) {
                    let all = self
                        .step_types
                        .get(&step.name)
                        .is_some_and(|step_type| step_type.quantifier == Some(Quantifier::AllOf));
                    // One act suffices for a singleton or at-least-one step. An all-of
                    // step needs one live act for every unit that was asked.
                    let count = if all { eval.units.len() } else { 1 };
                    records.extend(
                        eval.units
                            .iter()
                            .filter(|unit| unit.asked == Asked::Yes)
                            .filter_map(|unit| unit.act)
                            .take(count),
                    );
                }
                return true;
            }
            Term::Fact(fact) => {
                let subject = self.subject(&fact.slot, asked, unit);
                let held = self.fact(&fact.field, &subject);
                if !Self::fact_passes(fact, held.map(|held| &held.value)) {
                    return false;
                }
                held.map(|held| held.sequence)
            }
            Term::Observation(observation) => {
                let subject = self.subject(&observation.slot, asked, unit);
                let Some(held) = self.state.observations.iter().find(|held| {
                    held.word == observation.word && subject.matches(held.identity.as_deref())
                }) else {
                    return false;
                };
                Some(held.sequence)
            }
            Term::Check(check) => {
                let subject = self.subject(&check.slot, asked, unit);
                let Some(held) = self
                    .state
                    .latest_result(&check.name, &subject)
                    .filter(|held| check.accepts().contains(&held.word.as_str()))
                else {
                    return false;
                };
                Some(held.sequence)
            }
        };
        if let Some(records) = records {
            records.extend(record);
        }
        true
    }

    fn first_holding(
        &self,
        alternatives: &[Vec<Term>],
        by: &str,
        unit: Option<&Identity>,
    ) -> Option<usize> {
        alternatives.iter().position(|terms| {
            self.definition
                .condition_leaves(terms)
                .all(|term| self.holds(term, Some(by), unit))
        })
    }

    fn firing_alternative(&self, rule: &Rule, by: &str, unit: Option<&Identity>) -> Option<usize> {
        let alternative = self.first_holding(&rule.when, by, unit)?;
        self.first_holding(&rule.unless, by, unit)
            .is_none()
            .then_some(alternative)
    }

    fn rule_evidence(
        &self,
        rule: &Rule,
        alternative: usize,
        by: &str,
        unit: Option<&Identity>,
    ) -> Activation {
        let mut records = Vec::new();
        for term in self.definition.condition_leaves(&rule.when[alternative]) {
            let holds = self.holds_with_records(term, Some(by), unit, Some(&mut records));
            debug_assert!(holds);
        }
        records.sort_unstable();
        records.dedup();
        Activation {
            rule: rule.citation.clone(),
            alternative,
            records,
        }
    }

    /// Why no `activate` rule fires for a unit (ADR-222 A14.2): one entry per active
    /// `activate` rule of the step in the type's rule order, each with one entry per
    /// alternative of its `when` listing the alternative's own fact terms that do not hold
    /// because no fact is held for them. A term that holds with its fact absent is not listed,
    /// and an alternative missing no fact keeps its entry with `absent: []`.
    fn not_activated_rules(
        &self,
        rules: &[(usize, &Rule)],
        by: &str,
        unit: Option<&Identity>,
    ) -> Vec<Value> {
        rules
            .iter()
            .filter(|(_, rule)| rule.action == Action::Activate)
            .map(|(index, rule)| {
                let alternatives: Vec<Value> = rule
                    .when
                    .iter()
                    .enumerate()
                    .map(|(alternative, terms)| {
                        let absent: Vec<Value> = terms
                            .iter()
                            .filter_map(|term| match term {
                                Term::Fact(fact) => Some(fact),
                                _ => None,
                            })
                            .filter(|fact| {
                                let subject = self.subject(&fact.slot, Some(by), unit);
                                self.fact(&fact.field, &subject).is_none()
                                    && !Self::fact_passes(fact, None)
                            })
                            .map(|fact| {
                                let mut entry = json!({"field": fact.field});
                                if let Some(slot) = &fact.slot {
                                    entry["slot"] = json!(slot);
                                }
                                entry
                            })
                            .collect();
                        json!({"index": alternative, "absent": absent})
                    })
                    .collect();
                json!({"rule": index, "alternatives": alternatives})
            })
            .collect()
    }

    /// One term of a requirement, judged for one unit at `as_of_us`.
    fn judge(
        &self,
        term: &Term,
        requirement: &TypeRequirement,
        unit: Option<&Identity>,
        as_of_us: i64,
    ) -> Judged {
        let asked = requirement.per.as_deref();
        let mut judged = Judged::default();
        match term {
            Term::Step(_) | Term::Observation(_) | Term::Condition { .. } => {
                judged.failing = !self.holds(term, asked, unit);
            }
            Term::Check(check) => {
                let subject = self.subject(&check.slot, asked, unit);
                match self.state.latest_result(&check.name, &subject) {
                    None => {
                        let mut missing = json!({"check": check.name});
                        if let Some(about) = subject.about() {
                            missing["about"] = about;
                        }
                        judged.missing = Some(missing);
                    }
                    Some(held) => {
                        if !check.accepts().contains(&held.word.as_str()) {
                            judged.failing = true;
                            judged.cites.push(held.sequence);
                        }
                    }
                }
            }
            Term::Fact(fact) => {
                let subject = self.subject(&fact.slot, asked, unit);
                let held = self.fact(&fact.field, &subject);
                // A presence test judges presence itself, so it is never missing.
                if held.is_none() && fact.present.is_none() {
                    let mut missing = json!({"field": fact.field});
                    if let Some(about) = subject.about() {
                        missing["about"] = about;
                    }
                    judged.missing = Some(missing);
                } else if !Self::fact_passes(fact, held.map(|held| &held.value)) {
                    judged.failing = true;
                    judged.cites.extend(held.map(|held| held.sequence));
                }
                let limit = requirement
                    .max_age
                    .get(&fact.field)
                    .and_then(|raw| parse_max_age(raw).ok().map(|micros| (raw, micros)));
                if let (Some(held), Some((raw, micros))) = (held, limit) {
                    if as_of_us.saturating_sub(held.observed_us) > micros {
                        let mut stale = json!({
                            "field": fact.field,
                            "observed_at": crate::pack::format_time(held.observed_us),
                            "max_age": raw,
                            "refreshed_by": self.refreshed_by(&fact.field, fact.slot.as_deref()),
                        });
                        if let Some(about) = subject.about() {
                            stale["about"] = about;
                        }
                        judged.stale = Some(stale);
                    }
                }
            }
        }
        judged
    }

    /// Report a named condition at this as-of time without changing the contextual
    /// interpretation of its terms at a rule or a requirement's own use.
    fn condition_view(&self, condition: &Condition) -> Value {
        let mut view = json!({"name": condition.name});
        if let Some(note) = &condition.note {
            view["note"] = json!(note);
        }
        let holds = |slot, identity| {
            self.definition
                .condition_leaves(&condition.holds)
                .all(|term| self.holds(term, slot, identity))
        };
        if let Some(slot) = self.definition.condition_repeating_slot(condition) {
            let (held, not_held): (Vec<_>, Vec<_>) = self
                .state
                .bindings
                .get(slot)
                .into_iter()
                .flatten()
                .partition(|identity| holds(Some(slot), Some(*identity)));
            view["slot"] = json!(slot);
            view["held_for"] = json!(held);
            view["not_held_for"] = json!(not_held);
        } else {
            view["held"] = json!(holds(None, None));
        }
        view
    }

    /// The steps whose step type reads `field` about `slot` (A3.2), each with its `by`.
    fn refreshed_by(&self, field: &str, slot: Option<&str>) -> Vec<Value> {
        self.definition
            .steps
            .iter()
            .filter_map(|step| {
                let step_type = self.step_types.get(&step.name)?;
                step_type
                    .produces
                    .iter()
                    .any(|made| {
                        made.field == field
                            && made.slot.as_deref() == slot
                            && made.class == ProducedClass::Read
                    })
                    .then(|| json!({"step": step.name, "by": step_type.by}))
            })
            .collect()
    }
}

/// Steps in an order where every step comes after the steps it waits on and the steps its
/// rules test. Publication refused every cycle, so every step is placed.
fn evaluation_order(definition: &OperationType) -> Result<Vec<String>, String> {
    let mut deps: BTreeMap<&str, HashSet<&str>> = BTreeMap::new();
    for step in &definition.steps {
        deps.entry(step.name.as_str()).or_default().extend(
            step.after
                .iter()
                .chain(step.derived_after.iter())
                .map(String::as_str),
        );
    }
    for rule in &definition.rules {
        let entry = deps.entry(rule.step.as_str()).or_default();
        for term in rule
            .when
            .iter()
            .chain(&rule.unless)
            .flat_map(|terms| definition.condition_leaves(terms))
        {
            if let Term::Step(step) = term {
                entry.insert(step.name.as_str());
            }
        }
    }
    let mut placed: Vec<String> = Vec::with_capacity(definition.steps.len());
    let mut placed_set: HashSet<&str> = HashSet::new();
    while placed.len() < definition.steps.len() {
        let next = definition.steps.iter().find(|step| {
            !placed_set.contains(step.name.as_str())
                && deps
                    .get(step.name.as_str())
                    .is_none_or(|needs| needs.iter().all(|need| placed_set.contains(need)))
        });
        let Some(next) = next else {
            return Err(format!(
                "operation type {} v{} has a step cycle",
                definition.id, definition.version
            ));
        };
        placed_set.insert(next.name.as_str());
        placed.push(next.name.clone());
    }
    Ok(placed)
}

/// Where one sought input may be found (ADR-222 A1.4): the places that state the field about a
/// subject resolving to the requirement's slot, and the places that state its parent field.
#[derive(Debug, Default, Clone)]
pub(crate) struct Found {
    pub places: Vec<Value>,
    pub stated_in_part: Vec<Value>,
}

/// What was found for each (field, slot) sought, read from the forms pack before the frontier
/// is evaluated.
pub(crate) type Places = HashMap<(String, Option<String>), Found>;

/// The field a requirement seeks: the supply's field when the step is supplied it, else its own.
fn sought_field<'a>(step: &'a StepRef, need: &'a Requirement) -> (&'a str, Option<&'a str>) {
    let supply = step
        .supplies
        .iter()
        .find(|supply| supply.as_field == need.field);
    (
        supply.map_or(need.field.as_str(), |supply| supply.field.as_str()),
        supply.map(|supply| supply.from.as_str()),
    )
}

/// The item kind `missing_item` writes and `missing_sought` reads.
const INPUT_MISSING: &str = "input_missing";

/// Every (field, slot) an evaluated frontier finds missing, read from the `input_missing`
/// entries of its top-level `items`, in name order. Places are read only by `missing_item`,
/// which writes them into those entries' `places` and `stated_in_part`, so a view evaluated
/// without places names exactly the inputs whose places are worth reading. Objects nested in an
/// item (an identity, a supplier) and the `groups` copies are not read.
pub(crate) fn missing_sought(view: &Value) -> BTreeSet<(String, Option<String>)> {
    view["items"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|item| item["kind"] == INPUT_MISSING)
        .filter_map(|item| {
            let field = item["field"].as_str()?;
            let slot = item["slot"].as_str().map(str::to_owned);
            Some((field.to_owned(), slot))
        })
        .collect()
}

/// One `input_missing` item for each value `step` requires of `unit` that no record holds:
/// the field about the identity bound to the requirement's slot, or about the operation when
/// it names none. A supplied requirement seeks the supply's field. A requirement about a slot
/// other than the step's own is sought of every identity bound to it, one item each.
fn missing_inputs(
    definition: &OperationType,
    step_types: &HashMap<String, StepType>,
    places: &Places,
    state: &State,
    step: &StepRef,
    step_type: &StepType,
    unit: &Unit,
) -> Vec<Value> {
    let mut items = Vec::new();
    for need in &step_type.requires {
        let (sought, supplied_from) = sought_field(step, need);
        let abouts: Vec<Option<Option<&Identity>>> = match &need.slot {
            None => vec![None],
            Some(slot) if *slot == step_type.by => vec![Some(unit.identity.as_ref())],
            Some(slot) => match state.bindings.get(slot) {
                Some(bound) if !bound.is_empty() => bound.iter().map(|b| Some(Some(b))).collect(),
                _ => vec![Some(None)],
            },
        };
        let found = missing_item(
            definition,
            step_types,
            places,
            (step, step_type, unit),
            need,
            (sought, supplied_from),
        );
        for about in abouts {
            let present = match about {
                None => state.facts.contains_key(&(sought.to_owned(), None)),
                Some(Some(identity)) => state
                    .facts
                    .contains_key(&(sought.to_owned(), Some(identity.reference()))),
                Some(None) => false,
            };
            if present {
                continue;
            }
            let mut item = found.clone();
            if let Some(Some(identity)) = about {
                item["identity"] = json!(identity);
            }
            items.push(item);
        }
    }
    items
}

/// The `input_missing` item for one requirement, before it names the identity it is about.
fn missing_item(
    definition: &OperationType,
    step_types: &HashMap<String, StepType>,
    places: &Places,
    (step, step_type, unit): (&StepRef, &StepType, &Unit),
    need: &Requirement,
    (sought, supplied_from): (&str, Option<&str>),
) -> Value {
    let found = places
        .get(&(sought.to_owned(), need.slot.clone()))
        .cloned()
        .unwrap_or_default();
    let mut item = json!({
        "kind": INPUT_MISSING,
        "step": step.name,
        "act": step_type.act,
        "by": step_type.by,
        "supplier": unit_supplier(&step_type.by, unit.identity.as_ref()),
        "field": sought,
        "value_type": need.value_type,
        "places": found.places,
        "stated_in_part": found.stated_in_part,
    });
    if let Some(from) = supplied_from {
        item["as"] = json!(need.field);
        item["produced_by"] = json!([from]);
    } else {
        let producers: Vec<&str> = definition
            .steps
            .iter()
            .filter(|other| {
                step_types.get(&other.name).is_some_and(|other_type| {
                    other_type
                        .produces
                        .iter()
                        .any(|made| made.field == need.field && made.slot == need.slot)
                })
            })
            .map(|other| other.name.as_str())
            .collect();
        if !producers.is_empty() {
            item["produced_by"] = json!(producers);
        }
    }
    if let Some(slot) = &need.slot {
        item["slot"] = json!(slot);
    }
    if let Some(activation) = &unit.activation {
        item["activated"] = json!(activation);
    }
    item
}

/// Every item one requirement gives at `as_of_us`, unit by unit: `requirement_unmet` when a
/// term fails, `requirement_unknown` when one is missing, and `fact_stale` for each fact older
/// than its `max_age` (A3.2).
fn requirement_items(
    context: &Context<'_>,
    requirement: &TypeRequirement,
    as_of_us: i64,
) -> Vec<Value> {
    let bindings = &context.state.bindings;
    let units: Vec<Option<&Identity>> = match &requirement.per {
        Some(per) => bindings.get(per).into_iter().flatten().map(Some).collect(),
        None => vec![None],
    };
    let resolver_repeats = context
        .definition
        .slot(&requirement.resolved_by)
        .is_some_and(|slot| slot.repeats);
    let bound = bindings
        .get(&requirement.resolved_by)
        .cloned()
        .unwrap_or_default();
    let mut items = Vec::new();
    for unit in units {
        let base = |kind: &str| {
            let mut item = json!({
                "kind": kind,
                "requirement": requirement.name,
                "level": requirement.level.as_str(),
            });
            if resolver_repeats {
                item["supplier"] = json!({"slot": requirement.resolved_by});
                item["candidates"] = json!(bound);
            } else {
                item["supplier"] = unit_supplier(&requirement.resolved_by, bound.first());
            }
            if let Some(identity) = unit {
                item["identity"] = json!(identity);
            }
            item
        };
        let judged: Vec<Judged> = context
            .definition
            .condition_leaves(&requirement.holds)
            .map(|term| context.judge(term, requirement, unit, as_of_us))
            .collect();
        if judged.iter().any(|term| term.failing) {
            let mut cites: Vec<i64> = judged
                .iter()
                .filter(|term| term.failing)
                .flat_map(|term| term.cites.iter().copied())
                .collect();
            cites.sort_unstable();
            cites.dedup();
            let mut item = base("requirement_unmet");
            item["cites"] = json!(cites);
            items.push(item);
        }
        let looks_for: Vec<&Value> = judged
            .iter()
            .filter_map(|term| term.missing.as_ref())
            .collect();
        if !looks_for.is_empty() {
            let mut item = base("requirement_unknown");
            item["looks_for"] = json!(looks_for);
            items.push(item);
        }
        for stale in judged.iter().filter_map(|term| term.stale.as_ref()) {
            let mut item = base("fact_stale");
            if let (Value::Object(item), Value::Object(stale)) = (&mut item, stale) {
                item.extend(stale.clone());
            }
            items.push(item);
        }
    }
    items
}

fn rule_block(
    context: &Context<'_>,
    rules: &[(usize, &Rule)],
    requirements: &[(&TypeRequirement, Vec<Value>)],
    by: &str,
    unit: &Unit,
) -> Option<UnitBlock> {
    let identity = unit.identity.as_ref();
    for (_, rule) in rules.iter().filter(|(_, rule)| rule.action == Action::Hold) {
        if let Some((alternative, owner)) = context
            .firing_alternative(rule, by, identity)
            .zip(rule.owner.as_deref())
        {
            let mut evidence = json!(context.rule_evidence(rule, alternative, by, identity));
            evidence["owner"] = json!(owner);
            return Some(UnitBlock::Hold(evidence));
        }
    }
    for (_, rule) in rules
        .iter()
        .filter(|(_, rule)| rule.action == Action::Require)
    {
        let Some(alternative) = context.firing_alternative(rule, by, identity) else {
            continue;
        };
        let Some((requirement, items)) = requirements.iter().find(|(requirement, _)| {
            rule.requirement.as_deref() == Some(requirement.name.as_str())
        }) else {
            continue;
        };
        let same_slot = requirement.per.as_deref() == Some(by);
        let matched_identity = same_slot.then(|| json!(identity));
        let matching: Vec<_> = items
            .iter()
            .filter(|item| {
                matched_identity
                    .as_ref()
                    .is_none_or(|identity| item.get("identity") == Some(identity))
            })
            .collect();
        if !matching.is_empty() {
            let mut evidence = json!(context.rule_evidence(rule, alternative, by, identity));
            evidence["requirement"] = json!(requirement.name);
            evidence["level"] = json!(requirement.level.as_str());
            evidence["items"] = json!(matching);
            return Some(UnitBlock::Require(evidence));
        }
    }
    None
}

fn unit_supplier(by: &str, identity: Option<&Identity>) -> Value {
    match identity {
        Some(identity) => json!({"slot": by, "identity": identity}),
        None => json!({"slot": by}),
    }
}

/// Apply the records and evaluate every step, each after the steps it waits on and the steps its
/// rules test.
fn evaluate_steps<'a>(
    definition: &'a OperationType,
    step_types: &HashMap<String, StepType>,
    records: &[Applied],
) -> Result<Evaluated<'a>, String> {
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
    let mut evals: HashMap<String, StepEval> = HashMap::new();
    for name in &order {
        let step = definition
            .steps
            .iter()
            .find(|step| &step.name == name)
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
            .get(name.as_str())
            .map(Vec::as_slice)
            .unwrap_or_default();
        let has_activate = rules
            .iter()
            .any(|(_, rule)| rule.action == Action::Activate);
        let context = Context {
            state: &state,
            evals: &evals,
            definition,
            step_types,
        };
        let units: Vec<Unit> = identities
            .into_iter()
            .map(|identity| {
                let fires = |rule: &Rule| {
                    context.firing_alternative(rule, &step_type.by, identity.as_ref())
                };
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
                Unit {
                    identity,
                    asked,
                    act,
                    activation,
                }
            })
            .collect();
        let asked: Vec<&Unit> = units
            .iter()
            .filter(|unit| unit.asked == Asked::Yes)
            .collect();
        let is_done = match step_type.quantifier {
            Some(Quantifier::AllOf) => {
                !asked.is_empty() && asked.iter().all(|unit| unit.act.is_some())
            }
            Some(Quantifier::AtLeastOne) | None => asked.iter().any(|unit| unit.act.is_some()),
        };
        // Derived predecessors (ADR-222 A2.3) hold a step back as `after` does, and a
        // bypassed one passes its own predecessors on in the same way.
        let mut effective_after: Vec<String> = Vec::new();
        for after in step.after.iter().chain(step.derived_after.iter()) {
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
            name.clone(),
            StepEval {
                status,
                units,
                effective_after,
                optional_unbound,
            },
        );
    }
    Ok(Evaluated {
        state,
        evals,
        rules_by_step,
    })
}

/// Whether the type's outcome step is done.
fn outcome_done(definition: &OperationType, evals: &HashMap<String, StepEval>) -> bool {
    definition
        .steps
        .iter()
        .find(|step| step.outcome)
        .is_some_and(|step| {
            evals
                .get(&step.name)
                .is_some_and(|eval| eval.status == Status::Done)
        })
}

/// The steps whose units lead the frontier to requiring lines (ADR-222 A8.3), in the type's
/// order, each with the document type its step type names: a step owed, blocked or held with
/// an asked unit that has no act. Once the outcome is done no step leads to one, as no act is
/// listed then.
fn document_steps<'a>(
    definition: &'a OperationType,
    step_types: &'a HashMap<String, StepType>,
    evals: &HashMap<String, StepEval>,
) -> Vec<(&'a str, &'a str)> {
    if outcome_done(definition, evals) {
        return Vec::new();
    }
    definition
        .steps
        .iter()
        .filter_map(|step| {
            let document_type = step_types.get(&step.name)?.document_type.as_deref()?;
            let eval = evals.get(&step.name)?;
            let open = matches!(eval.status, Status::Owed | Status::Blocked | Status::Held)
                && eval
                    .units
                    .iter()
                    .any(|unit| unit.asked == Asked::Yes && unit.act.is_none());
            open.then_some((step.name.as_str(), document_type))
        })
        .collect()
}

/// The document types whose requiring lines the frontier reads for these records (A8.3), so
/// the caller reads only those from the forms pack.
pub(crate) fn document_types_sought(
    definition: &OperationType,
    step_types: &HashMap<String, StepType>,
    records: &[Applied],
) -> Result<BTreeSet<String>, String> {
    let Evaluated { evals, .. } = evaluate_steps(definition, step_types, records)?;
    Ok(document_steps(definition, step_types, &evals)
        .into_iter()
        .map(|(_, document_type)| document_type.to_owned())
        .collect())
}

/// Whether a requiring line owes a document, by the rule `forms.check` applies to every line:
/// `required`, `at_least_one_row` and `one_of` open it; `optional`, or no necessity, does not.
fn line_opens(line: &RequiringLine) -> bool {
    matches!(
        line.necessity.as_deref(),
        Some("required" | "at_least_one_row" | "one_of")
    )
}

/// The name of the slot whose `issuer_classes` hold the issuer class of `document_type`, when
/// the type has a class and a slot of the type holds it (A8.3).
fn issuer_slot<'a>(
    definition: &'a OperationType,
    requiring: &Requiring,
    document_type: &str,
) -> Option<&'a str> {
    let class = requiring.issuer_classes.get(document_type)?.as_deref()?;
    definition
        .slots
        .iter()
        .find(|slot| {
            slot.issuer_classes
                .as_ref()
                .is_some_and(|classes| classes.iter().any(|held| held == class))
        })
        .map(|slot| slot.name.as_str())
}

/// Whether a `document` record meets a requiring line of its type (A11.3): when a slot holds
/// the type's issuer class, only through an `issued_by` bound to that slot as of the read, so
/// nothing meets it while the slot is unbound; otherwise any record of the type meets it.
fn document_meets(
    definition: &OperationType,
    requiring: &Requiring,
    state: &State,
    held: &DocumentHeld,
) -> bool {
    match issuer_slot(definition, requiring, &held.document_type) {
        None => true,
        Some(slot) => held
            .issued_by
            .as_ref()
            .is_some_and(|issuer| state.is_bound(slot, &issuer.reference())),
    }
}

/// Whether a `document` record of `document_type` that meets its requiring lines applies.
fn type_met(
    definition: &OperationType,
    requiring: &Requiring,
    state: &State,
    document_type: &str,
) -> bool {
    state.documents.iter().any(|held| {
        held.document_type == document_type && document_meets(definition, requiring, state, held)
    })
}

/// What the requiring lines of a document type owe that no record meets (A8.3, A11.3, A13.2):
/// a line on its own, or a `one_of` group of one form revision, which owes one document for all
/// of its members.
enum Owed<'a> {
    Line(&'a RequiringLine),
    /// The group's members, in printed order.
    Group(Vec<&'a RequiringLine>),
}

impl<'a> Owed<'a> {
    /// The lines the item covers: the line, or the group's members in printed order.
    fn members(&self) -> &[&'a RequiringLine] {
        match self {
            Owed::Line(line) => std::slice::from_ref(line),
            Owed::Group(members) => members,
        }
    }

    /// The line whose document type, item and supplier the item gives: the line, or the
    /// group's first member (A13.2).
    fn first(&self) -> &'a RequiringLine {
        self.members()[0]
    }

    /// Whether two are the same line, or the same group.
    fn same(&self, other: &Owed<'_>) -> bool {
        match (self, other) {
            (Owed::Line(line), Owed::Line(held)) => line == held,
            (Owed::Group(members), Owed::Group(held)) => same_group(members[0], held[0]),
            _ => false,
        }
    }
}

/// Whether two `one_of` lines are of one group: the same group on the same form revision.
fn same_group(line: &RequiringLine, other: &RequiringLine) -> bool {
    line.group == other.group && line.form == other.form && line.revision == other.revision
}

/// What the requiring lines of `document_type` owe that no record meets (A8.3, A11.3, A13.2):
/// each line that owes a document as [`line_opens`] reads its necessity, is no `one_of` line
/// of a group, and that no `document` record meets; and each `one_of` group that no `document`
/// record meets through any of its members, once, with its members in printed order.
fn unmet_owed<'a>(
    definition: &OperationType,
    requiring: &'a Requiring,
    document_type: &str,
    state: &State,
) -> Vec<Owed<'a>> {
    let lines = requiring
        .lines
        .get(document_type)
        .map(Vec::as_slice)
        .unwrap_or_default();
    let mut owed: Vec<Owed<'a>> = Vec::new();
    for line in lines.iter().filter(|line| line_opens(line)) {
        if line.necessity.as_deref() != Some("one_of") || line.group.is_none() {
            owed.push(Owed::Line(line));
            continue;
        }
        let held = owed.iter().position(
            |entry| matches!(entry, Owed::Group(members) if same_group(members[0], line)),
        );
        match held {
            Some(at) => {
                if let Owed::Group(members) = &mut owed[at] {
                    members.push(line);
                }
            }
            None => owed.push(Owed::Group(vec![line])),
        }
    }
    owed.retain_mut(|entry| {
        if let Owed::Group(members) = entry {
            members.sort_by_key(|member| requiring.printed_place(member));
        }
        !entry
            .members()
            .iter()
            .any(|member| type_met(definition, requiring, state, &member.document_type))
    });
    owed
}

/// The `document` records of the lines' types that meet none of them because of who issued
/// them, each once, in sequence order (A11.3, A13.2).
fn unattested(
    definition: &OperationType,
    requiring: &Requiring,
    state: &State,
    lines: &[&RequiringLine],
) -> Vec<Value> {
    let mut held: Vec<&DocumentHeld> = state
        .documents
        .iter()
        .filter(|held| {
            lines
                .iter()
                .any(|line| line.document_type == held.document_type)
                && !document_meets(definition, requiring, state, held)
        })
        .collect();
    held.sort_by_key(|held| held.sequence);
    held.into_iter()
        .map(|held| {
            json!({
                "sequence": held.sequence,
                "issued_by": held.issued_by,
                "recorded_by": held.recorded_by,
            })
        })
        .collect()
}

/// The line as a `document_missing` item gives it, with `group` for a `one_of` line.
fn line_view(line: &RequiringLine) -> Value {
    let mut view = json!({
        "form": line.form,
        "revision": line.revision,
        "item": line.item,
        "necessity": line.necessity,
    });
    if let Some(group) = &line.group {
        view["group"] = json!(group);
    }
    view
}

/// The line a `document_missing` item and a `documents_unmet` entry give: the line, or for a
/// `one_of` group its first member's line with `members`, each `{item, document_type,
/// supplier}` in printed order (A13.2).
fn owed_view(
    definition: &OperationType,
    state: &State,
    requiring: &Requiring,
    owed: &Owed<'_>,
) -> Value {
    let mut view = line_view(owed.first());
    if let Owed::Group(members) = owed {
        view["members"] = json!(members
            .iter()
            .map(|member| json!({
                "item": member.item,
                "document_type": member.document_type,
                "supplier": line_supplier(definition, state, requiring, member),
            }))
            .collect::<Vec<_>>());
    }
    view
}

/// The suppliers an item or `documents_unmet` entry for a document is listed under: each
/// member's for a `one_of` group, else its own (A13.2).
fn owed_suppliers(owed: &Value) -> Vec<&Value> {
    match owed["line"]["members"].as_array() {
        Some(members) => members.iter().map(|member| &member["supplier"]).collect(),
        None => vec![&owed["supplier"]],
    }
}

/// Who supplies a missing document (A8.3): the slot whose `issuer_classes` holds the required
/// type's issuer class, with its bound identity, else that class.
fn line_supplier(
    definition: &OperationType,
    state: &State,
    requiring: &Requiring,
    line: &RequiringLine,
) -> Value {
    match issuer_slot(definition, requiring, &line.document_type) {
        Some(slot) => unit_supplier(
            slot,
            state.bindings.get(slot).and_then(|bound| bound.first()),
        ),
        None => json!({
            "issuer_class": requiring.issuer_classes.get(&line.document_type).cloned().flatten()
        }),
    }
}

/// The entries of `documents_unmet` for each open step that gives `documents_required`, keyed
/// by step: one per requiring line of the step's document type that gives `document_missing`,
/// and one per `one_of` group that gives it (A9.2, A13.2). A step with none is absent.
fn document_holds(
    definition: &OperationType,
    step_types: &HashMap<String, StepType>,
    evals: &HashMap<String, StepEval>,
    state: &State,
    requiring: &Requiring,
) -> HashMap<String, Vec<Value>> {
    let mut holds = HashMap::new();
    for (step, document_type) in document_steps(definition, step_types, evals) {
        if !step_types
            .get(step)
            .is_some_and(|step_type| step_type.documents_required)
        {
            continue;
        }
        let entries: Vec<Value> = unmet_owed(definition, requiring, document_type, state)
            .iter()
            .map(|owed| {
                let line = owed.first();
                json!({
                    "document_type": line.document_type,
                    "line": owed_view(definition, state, requiring, owed),
                    "supplier": line_supplier(definition, state, requiring, line),
                })
            })
            .collect();
        if !entries.is_empty() {
            holds.insert(step.to_owned(), entries);
        }
    }
    holds
}

/// The `document_missing` items (A8.3, A13.2): one per requiring line and one per `one_of`
/// group that [`unmet_owed`] gives, naming every step that led to it, under the slot whose
/// `issuer_classes` holds the required type's issuer class, else under that class; a group's
/// item gives its first member's type, item and supplier. An `act_owed` item of a step that
/// issues the missing type, owed by the same supplier, names itself as `issued_by_step` on every
/// item of that type and supplier, for a group on the member's entry, and is taken out of
/// `items` once (A8.4 as A14.1 words it); an `act_blocked` or `input_missing` item never is.
fn document_items(
    definition: &OperationType,
    step_types: &HashMap<String, StepType>,
    evals: &HashMap<String, StepEval>,
    state: &State,
    requiring: &Requiring,
    items: &mut Vec<Value>,
) -> Vec<Value> {
    let mut missing: Vec<(Owed<'_>, Vec<&str>)> = Vec::new();
    for (step, document_type) in document_steps(definition, step_types, evals) {
        for owed in unmet_owed(definition, requiring, document_type, state) {
            match missing.iter_mut().find(|(held, _)| held.same(&owed)) {
                Some((_, steps)) => {
                    if !steps.contains(&step) {
                        steps.push(step);
                    }
                }
                None => missing.push((owed, vec![step])),
            }
        }
    }
    let mut out = Vec::with_capacity(missing.len());
    // The `act_owed` items already folded, by document type and supplier, with the
    // `issued_by_step` each gives every later item of that type and supplier.
    let mut folded: Vec<(String, Value, Value)> = Vec::new();
    for (owed, steps) in missing {
        let first = owed.first();
        let mut item = json!({
            "kind": "document_missing",
            "document_type": first.document_type,
            "line": owed_view(definition, state, requiring, &owed),
            "steps": steps,
            "supplier": line_supplier(definition, state, requiring, first),
        });
        let others = unattested(definition, requiring, state, owed.members());
        if !others.is_empty() {
            item["unattested"] = json!(others);
        }
        for (at, member) in owed.members().iter().enumerate() {
            let supplier = line_supplier(definition, state, requiring, member);
            let Some(issued) = issuing_act(
                step_types,
                items,
                &mut folded,
                &supplier,
                &member.document_type,
            ) else {
                continue;
            };
            match owed {
                Owed::Line(_) => item["issued_by_step"] = issued,
                Owed::Group(_) => item["line"]["members"][at]["issued_by_step"] = issued,
            }
        }
        out.push(item);
    }
    out
}

/// The `issued_by_step` of the `act_owed` item of a step that issues `document_type`, owed by
/// `supplier` when the supplier names a bound identity (A8.4). The first item of a type and
/// supplier takes the act out of `items` and keeps it in `folded`; every later item of that
/// type and supplier names it from there (A14.1).
fn issuing_act(
    step_types: &HashMap<String, StepType>,
    items: &mut Vec<Value>,
    folded: &mut Vec<(String, Value, Value)>,
    supplier: &Value,
    document_type: &str,
) -> Option<Value> {
    if let Some((_, _, issued)) = folded
        .iter()
        .find(|(held_type, held, _)| held_type == document_type && held == supplier)
    {
        return Some(issued.clone());
    }
    let identity = supplier.get("identity")?;
    let index = items.iter().position(|owed| {
        owed["kind"] == "act_owed"
            && owed["supplier"] == *supplier
            && owed["step"]
                .as_str()
                .and_then(|step| step_types.get(step))
                .and_then(|step_type| step_type.document_type.as_deref())
                == Some(document_type)
    })?;
    let owed = items.remove(index);
    let issued = json!({"step": owed["step"], "identity": identity});
    folded.push((document_type.to_owned(), supplier.clone(), issued.clone()));
    Some(issued)
}

/// The answers the frontier gives `forms.check` for one form revision (ADR-222 A12.2), from the
/// operation's facts as of the read, the latest for each identity and field. A fact about an
/// identity bound to the slot a declared subject resolves to answers that subject at the
/// identity's row, its place in the slot's binding order, or row 1 for a slot that does not
/// repeat; one past the rows the revision prints is not sent. A fact about the operation names
/// no subject. A fact carries no state, so it answers lines in the current state only.
pub(crate) fn form_answers(
    definition: &OperationType,
    records: &[Applied],
    check: &FormCheck,
    form: &str,
) -> Vec<Value> {
    let state = State::apply(records, &definition.reopens);
    let mut facts: Vec<(&(String, Option<String>), &FactHeld)> = state.facts.iter().collect();
    facts.sort_by_key(|(key, _)| *key);
    let mut answers = Vec::new();
    for ((field, about), held) in facts {
        let Some(reference) = about else {
            answers.push(json!({"field": field, "value": held.value}));
            continue;
        };
        for (subject, slot) in &check.slots {
            let Some(slot) = slot else {
                continue;
            };
            let Some(place) = state
                .bindings
                .get(slot)
                .and_then(|bound| bound.iter().position(|held| held.reference() == *reference))
            else {
                continue;
            };
            let repeats = definition
                .slots
                .iter()
                .any(|held| held.name == *slot && held.repeats);
            let row = if repeats { place as u64 + 1 } else { 1 };
            if row > check.printed_rows(subject, field) {
                continue;
            }
            answers.push(json!({
                "subject": subject,
                "form": form,
                "field": field,
                "row": row,
                "value": held.value,
            }));
        }
    }
    answers
}

/// Why A12.4 leaves a line out of the items, or A13.1 finds a requiring line owed by nobody.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LeftOutBy {
    Rule,
    OptionalSlotUnbound,
    Optional,
    NoNecessity,
    SlotUnbound,
    SubjectUnresolved,
    LineWithoutField,
    RowUnbound,
}

/// The lines A12.4 leaves out of the items, each counted once under the first reason that
/// applies, however many rows it prints.
#[derive(Default)]
struct LeftOut {
    counts: HashMap<&'static str, u64>,
    seen: HashSet<(String, String, String)>,
    /// Each required slot left unbound that a line of a checked revision waits on, with the
    /// steps that lead to that revision, in the order met.
    waiting: Vec<(String, Vec<String>)>,
}

impl LeftOut {
    /// A required slot that is unbound and that a line waits on gives `slot_unbound`, its steps
    /// being the steps that lead to the line's form (A12.4).
    fn wait_on(&mut self, slot: &str, steps: &[&str]) {
        let at = match self.waiting.iter().position(|(held, _)| held == slot) {
            Some(at) => at,
            None => {
                self.waiting.push((slot.to_owned(), Vec::new()));
                self.waiting.len() - 1
            }
        };
        let held = &mut self.waiting[at].1;
        for step in steps {
            if !held.iter().any(|known| known == step) {
                held.push((*step).to_owned());
            }
        }
    }

    fn count(&mut self, check: &FormCheck, line: &str, by: LeftOutBy) {
        if !self
            .seen
            .insert((check.form.clone(), check.revision.clone(), line.to_owned()))
        {
            return;
        }
        let key = match by {
            LeftOutBy::Rule => "rule",
            LeftOutBy::OptionalSlotUnbound => "optional_slot_unbound",
            LeftOutBy::Optional => "optional",
            LeftOutBy::NoNecessity => "no_necessity",
            LeftOutBy::SlotUnbound => "slot_unbound",
            LeftOutBy::SubjectUnresolved => "subject_unresolved",
            LeftOutBy::LineWithoutField => "line_without_field",
            LeftOutBy::RowUnbound => "row_unbound",
        };
        *self.counts.entry(key).or_default() += 1;
    }

    fn view(&self, keys: &[&str]) -> Value {
        Value::Object(
            keys.iter()
                .map(|key| {
                    (
                        (*key).to_owned(),
                        json!(self.counts.get(key).copied().unwrap_or(0)),
                    )
                })
                .collect(),
        )
    }
}

/// The slot a line's subject resolves to and the identities bound there, none for a line about
/// no subject, or why the line gives no item (A12.4): the subject resolves to no slot or is
/// undecided, or its slot is unbound.
fn line_slot<'a>(
    definition: &'a OperationType,
    state: &'a State,
    check: &FormCheck,
    subject: Option<&str>,
) -> Result<Option<(&'a crate::definition::Slot, &'a [Identity])>, LeftOutBy> {
    let Some(subject) = subject else {
        return Ok(None);
    };
    let Some(Some(name)) = check.slot_of(subject) else {
        return Err(LeftOutBy::SubjectUnresolved);
    };
    let Some(slot) = definition.slots.iter().find(|slot| slot.name == *name) else {
        return Err(LeftOutBy::SubjectUnresolved);
    };
    match state.bindings.get(name).map(Vec::as_slice) {
        Some(bound) if !bound.is_empty() => Ok(Some((slot, bound))),
        _ if slot.required => Err(LeftOutBy::SlotUnbound),
        _ => Err(LeftOutBy::OptionalSlotUnbound),
    }
}

/// The steps whose units lead the frontier to a checked revision (A12.1), each once, in the
/// type's order; none once every step naming one of its document types is done.
fn check_steps<'a>(
    definition: &'a OperationType,
    step_types: &'a HashMap<String, StepType>,
    evals: &HashMap<String, StepEval>,
    check: &FormCheck,
) -> Vec<&'a str> {
    let mut steps: Vec<&str> = Vec::new();
    for (step, document_type) in document_steps(definition, step_types, evals) {
        if check.document_types.contains(document_type) && !steps.contains(&step) {
            steps.push(step);
        }
    }
    steps
}

/// A `one_of` group of a checked revision as A13.2 counts it: whether an asked member does not
/// wait, and each waiting member with its printed place and reason.
#[derive(Default)]
struct GroupWaits {
    covered: bool,
    waiting: Vec<(usize, String, LeftOutBy)>,
}

/// The requiring lines that A12.4 does not leave out (A12.5): a line the form's rules do not
/// ask, or whose subject's slot is unbound or unresolved, gives no `document_missing`, holds no
/// unit back, and is no member of its `one_of` group. Each line left out is counted, except
/// that a `one_of` group whose every asked member waits is counted once, under the reason of
/// its first printed member (A13.2). An asked requiring line that owes no document, `optional`
/// or with no necessity, is counted under that reason when no `document` record meets it,
/// whatever its slot, unless its slot is optional and unbound (A13.1).
fn asked_requiring(
    definition: &OperationType,
    step_types: &HashMap<String, StepType>,
    evals: &HashMap<String, StepEval>,
    state: &State,
    requiring: &Requiring,
    left_out: &mut LeftOut,
) -> Requiring {
    let mut dropped: HashSet<(String, String, String)> = HashSet::new();
    let mut printed: HashMap<(String, String, String), usize> = HashMap::new();
    for check in &requiring.checks {
        for (line, place) in &check.printed {
            printed.insert(
                (check.form.clone(), check.revision.clone(), line.clone()),
                *place,
            );
        }
        let steps = check_steps(definition, step_types, evals, check);
        if steps.is_empty() {
            continue;
        }
        let mut groups: BTreeMap<String, GroupWaits> = BTreeMap::new();
        for entry in &check.requiring {
            let not_owed = match entry["necessity"].as_str() {
                Some("required" | "at_least_one_row" | "one_of") => None,
                Some("optional") => Some(LeftOutBy::Optional),
                None => Some(LeftOutBy::NoNecessity),
                Some(_) => continue,
            };
            let line = entry["line"].as_str().unwrap_or_default().to_owned();
            let about = entry["about"].as_str();
            let reason = if entry["asked"].as_bool() == Some(false) {
                Some(LeftOutBy::Rule)
            } else {
                match (line_slot(definition, state, check, about).err(), not_owed) {
                    (Some(LeftOutBy::OptionalSlotUnbound), _) => {
                        Some(LeftOutBy::OptionalSlotUnbound)
                    }
                    // Binding a slot would not make the line owed (A13.1).
                    (_, Some(by)) => {
                        let document_type = entry["document_type"].as_str().unwrap_or_default();
                        (!type_met(definition, requiring, state, document_type)).then_some(by)
                    }
                    (reason, None) => {
                        if reason == Some(LeftOutBy::SlotUnbound) {
                            if let Some(Some(slot)) = about.and_then(|about| check.slot_of(about)) {
                                left_out.wait_on(slot, &steps);
                            }
                        }
                        reason
                    }
                }
            };
            let group = entry["group"]
                .as_str()
                .filter(|_| entry["necessity"] == "one_of");
            let Some(reason) = reason else {
                if let Some(group) = group {
                    groups.entry(group.to_owned()).or_default().covered = true;
                }
                continue;
            };
            let waits = matches!(
                reason,
                LeftOutBy::SlotUnbound | LeftOutBy::SubjectUnresolved
            );
            match group {
                Some(group) if waits => {
                    let place = check.printed.get(&line).copied().unwrap_or(usize::MAX);
                    groups.entry(group.to_owned()).or_default().waiting.push((
                        place,
                        line.clone(),
                        reason,
                    ));
                }
                _ => left_out.count(check, &format!("requires:{line}"), reason),
            }
            dropped.insert((check.form.clone(), check.revision.clone(), line));
        }
        // A group owes one document, so a group whose every asked member waits is counted once;
        // with a member it still covers, each waiting member is counted on its own (A13.2).
        for group in groups.into_values() {
            let mut waiting = group.waiting;
            waiting.sort_by_key(|(place, _, _)| *place);
            let counted = if group.covered { waiting.len() } else { 1 };
            for (_, line, reason) in waiting.into_iter().take(counted) {
                left_out.count(check, &format!("requires:{line}"), reason);
            }
        }
    }
    let lines = requiring
        .lines
        .iter()
        .map(|(document_type, lines)| {
            let kept = lines
                .iter()
                .filter(|line| {
                    !dropped.contains(&(
                        line.form.clone(),
                        line.revision.clone(),
                        line.line.clone(),
                    ))
                })
                .cloned()
                .collect();
            (document_type.clone(), kept)
        })
        .collect();
    Requiring {
        lines,
        issuer_classes: requiring.issuer_classes.clone(),
        checks: Vec::new(),
        printed,
    }
}

/// Who supplies a missing value (A12.3): the slot the line's `known_to` subject resolves to,
/// or, for a line with no `known_to`, the slot its `filled_by` subject resolves to, with the
/// identity bound there for the item's row when it is the line's own slot, or the one bound to
/// a slot that does not repeat. A line with `known_to` never reads `filled_by`. When the subject
/// so chosen resolves to no slot, it is `{subject}`, naming that subject; a line with neither
/// gives null.
fn value_supplier(
    definition: &OperationType,
    state: &State,
    check: &FormCheck,
    view: &Value,
    own: Option<(&str, Option<&Identity>)>,
) -> Value {
    let Some(subject) = view["known_to"]
        .as_str()
        .or_else(|| view["filled_by"].as_str())
    else {
        return Value::Null;
    };
    let Some(Some(slot)) = check.slot_of(subject) else {
        return json!({"subject": subject});
    };
    let identity = match own {
        Some((name, identity)) if name == slot => identity,
        _ if definition
            .slots
            .iter()
            .any(|held| held.name == *slot && !held.repeats) =>
        {
            state.bindings.get(slot).and_then(|bound| bound.first())
        }
        _ => None,
    };
    unit_supplier(slot, identity)
}

/// The form id and revision a `forms.subjects` reply names. A reply that names either one not
/// cannot be checked, and it is refused rather than passed over: a form left unchecked would
/// read as a form with no finding.
pub(crate) fn subjects_revision<'a>(
    form_id: &str,
    declared: &'a Value,
) -> Result<(&'a str, &'a str), String> {
    let id = declared["form"]["id"]
        .as_str()
        .ok_or_else(|| format!("forms.subjects of {form_id} named no form_id"))?;
    let revision = declared["form"]["revision"]
        .as_str()
        .ok_or_else(|| format!("forms.subjects of {form_id} named no revision"))?;
    Ok((id, revision))
}

/// Reads the parts of a `forms.check` reply the frontier uses into `check` (A12.1, A12.4):
/// the `missing` and `line_without_field` findings, the `requiring` listing and the
/// `lines_not_asked` count. A reply whose `findings` or `requiring` is absent or not a list,
/// whose `lines_not_asked` is absent or not a count, or with a `requiring` entry that does not
/// say whether it is `asked`, is refused naming the key: read as empty, zero or asked, a check
/// that did not run would read as one that found nothing. The kept findings then pass
/// [`check_findings`].
pub(crate) fn read_check_reply(check: &mut FormCheck, reply: &Value) -> Result<(), String> {
    let of = format!("forms.check of {} revision {}", check.form, check.revision);
    let list = |key: &str| {
        reply[key]
            .as_array()
            .ok_or_else(|| format!("{of} gave no `{key}` list"))
    };
    let findings = list("findings")?;
    let requiring = list("requiring")?;
    let not_asked = reply["lines_not_asked"]
        .as_u64()
        .ok_or_else(|| format!("{of} gave no `lines_not_asked` count"))?;
    if requiring
        .iter()
        .any(|entry| entry["asked"].as_bool().is_none())
    {
        return Err(format!("{of} listed a requiring line with no `asked` flag"));
    }
    check.findings = findings
        .iter()
        .filter(|finding| {
            matches!(
                finding["kind"].as_str(),
                Some("missing" | "line_without_field")
            )
        })
        .cloned()
        .collect();
    check.requiring = requiring.clone();
    check.not_asked = not_asked;
    check_findings(check)
}

/// Refuses a `forms.check` reply the frontier cannot read whole (A12.3, A12.4): a kept finding
/// that names no printed line, a printed line with no id, a line the revision's outline does
/// not print, or a requiring line with no line id. Each would otherwise be passed over, and a
/// check that did not run would read as no finding.
pub(crate) fn check_findings(check: &FormCheck) -> Result<(), String> {
    let of = format!("forms.check of {} revision {}", check.form, check.revision);
    for finding in &check.findings {
        let kind = finding["kind"].as_str().unwrap_or_default();
        let printed: Vec<&Value> = match kind {
            "missing" => finding["lines"].as_array().into_iter().flatten().collect(),
            "line_without_field" => [&finding["line"]]
                .into_iter()
                .filter(|line| !line.is_null())
                .collect(),
            _ => continue,
        };
        if printed.is_empty() {
            return Err(format!("{of} listed a {kind} finding with no printed line"));
        }
        for line in printed {
            let Some(id) = line["id"].as_str() else {
                return Err(format!("{of} listed a {kind} line with no id"));
            };
            if !check.items.contains_key(id) {
                return Err(format!(
                    "{of} listed line {id}, which the revision's outline does not print"
                ));
            }
        }
    }
    // The frontier keys each requiring line on its id: an entry without one could not be left
    // out (A12.4), so it is refused rather than read as some other line.
    if check
        .requiring
        .iter()
        .any(|entry| entry["line"].as_str().is_none())
    {
        return Err(format!("{of} listed a requiring line with no line id"));
    }
    Ok(())
}

/// The `value_missing` items (A12.3): one per `missing` finding of each checked revision that
/// an open step leads to, except the findings A12.4 leaves out, which are counted. The
/// findings have passed [`check_findings`], so each names at least one line the outline prints.
fn value_items(
    definition: &OperationType,
    step_types: &HashMap<String, StepType>,
    evals: &HashMap<String, StepEval>,
    state: &State,
    checks: &[FormCheck],
    left_out: &mut LeftOut,
) -> Vec<Value> {
    let mut out = Vec::new();
    for check in checks {
        let steps = check_steps(definition, step_types, evals, check);
        if steps.is_empty() {
            continue;
        }
        *left_out.counts.entry("rule").or_default() += check.not_asked;
        for finding in &check.findings {
            let printed: Vec<&Value> = match finding["kind"].as_str() {
                Some("missing") => finding["lines"].as_array().into_iter().flatten().collect(),
                Some("line_without_field") => vec![&finding["line"]],
                _ => continue,
            };
            let ids: Vec<&str> = printed
                .iter()
                .filter_map(|line| line["id"].as_str())
                .collect();
            let Some(first) = ids.first().and_then(|id| check.items.get(*id)) else {
                continue;
            };
            let group = finding["group"].as_str();
            let subject = finding["subject"].as_str().or(first["about"].as_str());
            let placed = match line_slot(definition, state, check, subject) {
                Ok(placed) => placed,
                Err(reason) => {
                    if reason == LeftOutBy::SlotUnbound {
                        if let Some(Some(slot)) = subject.and_then(|subject| check.slot_of(subject))
                        {
                            left_out.wait_on(slot, &steps);
                        }
                    }
                    for id in &ids {
                        left_out.count(check, id, reason);
                    }
                    continue;
                }
            };
            if finding["kind"] == "line_without_field" {
                for id in &ids {
                    left_out.count(check, id, LeftOutBy::LineWithoutField);
                }
                continue;
            }
            let necessity = if group.is_some() {
                "one_of"
            } else if ids
                .iter()
                .filter_map(|id| check.items.get(*id))
                .any(|view| view["necessity"] == "required")
            {
                "required"
            } else {
                "at_least_one_row"
            };
            let row = finding["row"].as_u64();
            let identity: Option<&Identity> = match placed {
                None => None,
                Some((slot, bound)) => {
                    if group.is_some() {
                        (!slot.repeats).then(|| bound.first()).flatten()
                    } else if necessity == "at_least_one_row" {
                        None
                    } else {
                        match row {
                            Some(row) if slot.repeats => {
                                match bound.get(row.saturating_sub(1) as usize) {
                                    Some(identity) => Some(identity),
                                    None => {
                                        for id in &ids {
                                            left_out.count(check, id, LeftOutBy::RowUnbound);
                                        }
                                        continue;
                                    }
                                }
                            }
                            Some(row) => (row == 1).then(|| bound.first()).flatten(),
                            None => bound.first(),
                        }
                    }
                }
            };
            let slot = placed.map(|(slot, _)| slot.name.as_str());
            let field = if finding["field"].is_string() {
                finding["field"].clone()
            } else {
                first["field"].clone()
            };
            let line_state = if group.is_some() {
                first["state"].clone()
            } else {
                finding["state"].clone()
            };
            let mut line = json!({
                "form": check.form,
                "revision": check.revision,
                "items": printed,
                "necessity": necessity,
            });
            if let Some(row) = row {
                line["row"] = json!(row);
            }
            if let Some(group) = group {
                line["group"] = json!(group);
            }
            if !line_state.is_null() {
                line["state"] = line_state;
            }
            let supplier = value_supplier(
                definition,
                state,
                check,
                first,
                slot.map(|name| (name, identity)),
            );
            let mut item = json!({
                "kind": "value_missing",
                "field": field,
                "line": line,
                "subject": subject,
                "slot": slot,
                "steps": steps,
                "supplier": supplier,
            });
            if let Some(identity) = identity {
                item["identity"] = json!(identity);
            }
            // A type that declares its facts refuses a fact it does not declare, so a line
            // asking one is never answered (A12.3).
            if let (Some(facts), Some(field)) = (&definition.facts, field.as_str()) {
                let fold = crate::definition::fold;
                let declared = facts
                    .iter()
                    .any(|fact| fold(&fact.field) == fold(field) && fact.slot.as_deref() == slot);
                if !declared {
                    item["fact_declared"] = json!(false);
                }
            }
            out.push(item);
        }
    }
    out
}

/// Read the frontier of one operation from its records, already cut to the as-of time and in
/// the order they apply.
#[allow(clippy::too_many_arguments)]
pub(crate) fn evaluate(
    definition: &OperationType,
    step_types: &HashMap<String, StepType>,
    places: &Places,
    requiring: &Requiring,
    records: &[Applied],
    opened_by: &str,
    group_by: GroupBy,
    as_of_us: i64,
) -> Result<Value, String> {
    let Evaluated {
        state,
        evals,
        rules_by_step,
    } = evaluate_steps(definition, step_types, records)?;
    // A requiring line that A12.4 leaves out is neither met nor missing (A12.5): every read of
    // requiring lines below sees only the lines asked.
    let mut left_out = LeftOut::default();
    let checks = &requiring.checks;
    let requiring = &asked_requiring(
        definition,
        step_types,
        &evals,
        &state,
        requiring,
        &mut left_out,
    );
    let opener = json!({"opener": opened_by});
    let suppliers_of = |name: &str| -> Vec<Value> {
        let Some(eval) = evals.get(name) else {
            return Vec::new();
        };
        if eval.status == Status::Held {
            return vec![opener.clone()];
        }
        let by = step_types
            .get(name)
            .map(|t| t.by.as_str())
            .unwrap_or_default();
        eval.units
            .iter()
            .filter(|unit| unit.asked == Asked::Yes && unit.act.is_none())
            .map(|unit| unit_supplier(by, unit.identity.as_ref()))
            .collect()
    };

    let outcome = definition
        .steps
        .iter()
        .find(|step| step.outcome)
        .map(|step| step.name.clone());
    let complete = outcome_done(definition, &evals);
    // Units of a step that hands in its documents are held back while a requiring line of its
    // document type is not met (A9.2).
    let document_holds = document_holds(definition, step_types, &evals, &state, requiring);

    // A hold or requirement does not change which recorded acts count. With completion
    // settled, a requirement can read any step's done state, including a later step.
    let context = Context {
        state: &state,
        evals: &evals,
        definition,
        step_types,
    };
    let requirements: Vec<_> = definition
        .requirements
        .iter()
        .map(|requirement| {
            (
                requirement,
                requirement_items(&context, requirement, as_of_us),
            )
        })
        .collect();
    let mut items: Vec<Value> = Vec::new();
    let mut held: Vec<(String, Vec<String>)> = Vec::new();
    let mut not_asked: Vec<Value> = Vec::new();
    let mut steps_view: Vec<Value> = Vec::new();
    for step in &definition.steps {
        let (Some(eval), Some(step_type)) = (evals.get(&step.name), step_types.get(&step.name))
        else {
            continue;
        };
        let rules = rules_by_step
            .get(step.name.as_str())
            .map(Vec::as_slice)
            .unwrap_or_default();
        let pending: Vec<_> = if matches!(eval.status, Status::Owed | Status::Blocked) {
            eval.units
                .iter()
                .filter(|unit| unit.asked == Asked::Yes && unit.act.is_none())
                .map(|unit| {
                    (
                        unit,
                        rule_block(&context, rules, &requirements, &step_type.by, unit),
                    )
                })
                .collect()
        } else {
            Vec::new()
        };
        let status = if eval.status == Status::Owed
            && !pending.is_empty()
            && pending.iter().all(|(_, block)| block.is_some())
        {
            Status::Blocked
        } else {
            eval.status
        };
        let mut view = json!({"step": step.name, "status": status.as_str()});
        // Items have their unit's evidence. The shared step row uses the first activated unit.
        if let Some(activation) = eval.units.iter().find_map(|unit| unit.activation.as_ref()) {
            view["activated"] = json!(activation);
        }
        // A void act stays in the history, named with the observation that voided it (A3.3).
        let void: Vec<Value> = state
            .acts
            .get(&step.name)
            .into_iter()
            .flatten()
            .filter_map(|act| {
                let voided_by = act.voided_by?;
                let mut entry = json!({"sequence": act.sequence, "voided_by": voided_by});
                if let Some(identity) = &act.identity {
                    entry["identity"] = json!(identity);
                }
                Some(entry)
            })
            .collect();
        if !void.is_empty() {
            view["void"] = json!(void);
        }
        steps_view.push(view);
        let view_index = steps_view.len() - 1;
        if eval.optional_unbound {
            not_asked.push(json!({
                "step": step.name,
                "reason": "optional_slot_unbound",
                "slot": step_type.by,
            }));
        }
        for unit in &eval.units {
            let mut entry = match unit.asked {
                Asked::Yes => continue,
                Asked::Skipped { rule, alternative } => json!({
                    "step": step.name,
                    "reason": "skipped",
                    "rule": rule,
                    "alternative": alternative,
                }),
                Asked::NotActivated => json!({
                    "step": step.name,
                    "reason": "not_activated",
                    "rules": context.not_activated_rules(
                        rules,
                        &step_type.by,
                        unit.identity.as_ref(),
                    ),
                }),
            };
            if let Some(identity) = &unit.identity {
                entry["identity"] = json!(identity);
            }
            not_asked.push(entry);
        }
        if complete {
            continue;
        }
        match eval.status {
            Status::Held => match held.iter_mut().find(|(slot, _)| *slot == step_type.by) {
                Some((_, steps)) => steps.push(step.name.clone()),
                None => held.push((step_type.by.clone(), vec![step.name.clone()])),
            },
            Status::Owed | Status::Blocked => {
                let waits_on: Vec<Value> = eval
                    .effective_after
                    .iter()
                    .filter(|after| {
                        evals
                            .get(*after)
                            .is_some_and(|prior| prior.status != Status::Done)
                    })
                    .map(|after| json!({"step": after, "suppliers": suppliers_of(after)}))
                    .collect();
                let unmet = document_holds.get(&step.name);
                let mut inputs_missing = false;
                for (unit, block) in pending {
                    let owed = eval.status == Status::Owed && block.is_none();
                    if owed {
                        // A step whose predecessors are done is owed only once every input it
                        // requires is recorded (ADR-222 A2.4).
                        let missing = missing_inputs(
                            definition, step_types, places, &state, step, step_type, unit,
                        );
                        if !missing.is_empty() {
                            items.extend(missing);
                            inputs_missing = true;
                            continue;
                        }
                    }
                    let mut item = json!({
                        "kind": if owed && unmet.is_none() { "act_owed" } else { "act_blocked" },
                        "step": step.name,
                        "act": step_type.act,
                        "by": step_type.by,
                        "supplier": unit_supplier(&step_type.by, unit.identity.as_ref()),
                    });
                    if let Some(identity) = &unit.identity {
                        item["identity"] = json!(identity);
                    }
                    if let Some(quantifier) = step_type.quantifier {
                        item["quantifier"] = json!(quantifier.as_str());
                    }
                    if let Some(activation) = &unit.activation {
                        item["activated"] = json!(activation);
                    }
                    if !waits_on.is_empty() {
                        item["waits_on"] = json!(waits_on);
                    }
                    match block {
                        Some(UnitBlock::Hold(evidence)) => item["held_by"] = evidence,
                        Some(UnitBlock::Require(evidence)) => item["required_by"] = evidence,
                        None => {}
                    }
                    if let Some(unmet) = unmet {
                        item["documents_unmet"] = json!(unmet);
                    }
                    items.push(item);
                }
                // A step reads blocked when every asked unit without an act is held back or
                // waiting (A9.2); a unit with an input missing is neither.
                if eval.status == Status::Owed && unmet.is_some() && !inputs_missing {
                    steps_view[view_index]["status"] = json!(Status::Blocked.as_str());
                }
            }
            Status::Done | Status::Bypassed => {}
        }
    }
    let documents = document_items(
        definition, step_types, &evals, &state, requiring, &mut items,
    );
    items.extend(documents);
    items.extend(value_items(
        definition,
        step_types,
        &evals,
        &state,
        checks,
        &mut left_out,
    ));
    // A required slot a checked line waits on gives one item, merged with the item a held step
    // already gives (A12.4).
    for (slot, steps) in std::mem::take(&mut left_out.waiting) {
        match held.iter_mut().find(|(held, _)| *held == slot) {
            Some((_, held_steps)) => {
                for step in steps {
                    if !held_steps.contains(&step) {
                        held_steps.push(step);
                    }
                }
            }
            None => held.push((slot, steps)),
        }
    }
    for (slot, steps) in held {
        items.push(json!({
            "kind": "slot_unbound",
            "slot": slot,
            "supplier": opener,
            "holds_steps": steps,
        }));
    }
    // Requirement items are given whether or not the outcome is done (A3.2).
    items.extend(requirements.into_iter().flat_map(|(_, items)| items));

    let group_key = |supplier: &Value| -> Value {
        match group_by {
            GroupBy::Supplier => supplier.clone(),
            GroupBy::By => match supplier.get("slot") {
                Some(slot) => json!({"slot": slot}),
                None => supplier.clone(),
            },
        }
    };
    let mut groups: Vec<(Value, Vec<Value>)> = Vec::new();
    for item in &items {
        let mut keys: Vec<Value> = Vec::new();
        if item["kind"] == "act_blocked" {
            for wait in item["waits_on"].as_array().into_iter().flatten() {
                for supplier in wait["suppliers"].as_array().into_iter().flatten() {
                    keys.push(group_key(supplier));
                }
            }
            if let Some(owner) = item["held_by"].get("owner") {
                keys.push(json!({"owner": owner}));
            } else if keys.is_empty() {
                keys.push(group_key(&item["supplier"]));
            }
            for entry in item["documents_unmet"].as_array().into_iter().flatten() {
                keys.extend(owed_suppliers(entry).into_iter().map(&group_key));
            }
        } else if item["kind"] == "document_missing" {
            // A `one_of` group's item is listed under each member's supplier (A13.2).
            keys.extend(owed_suppliers(item).into_iter().map(&group_key));
        } else {
            keys.push(group_key(&item["supplier"]));
        }
        let mut seen: Vec<Value> = Vec::new();
        for key in keys {
            if seen.contains(&key) {
                continue;
            }
            seen.push(key.clone());
            match groups.iter_mut().find(|(held, _)| *held == key) {
                Some((_, members)) => members.push(item.clone()),
                None => groups.push((key, vec![item.clone()])),
            }
        }
    }

    let mut view = json!({
        "complete": complete,
        "outcome_step": outcome,
        "items": items,
        "groups": groups
            .into_iter()
            .map(|(supplier, items)| json!({"supplier": supplier, "items": items}))
            .collect::<Vec<_>>(),
        "not_asked": {"count": not_asked.len(), "steps": not_asked},
        "lines_not_asked": left_out.view(&["rule", "optional_slot_unbound"]),
        "lines_not_owed": left_out.view(&["optional", "no_necessity"]),
        "lines_waiting": left_out.view(&[
            "slot_unbound",
            "subject_unresolved",
            "line_without_field",
            "row_unbound",
        ]),
        "steps": steps_view,
    });
    if !definition.conditions.is_empty() {
        view["conditions"] = json!(definition
            .conditions
            .iter()
            .map(|condition| context.condition_view(condition))
            .collect::<Vec<_>>());
    }
    Ok(view)
}

/// The findings `operation.check` reads from one operation's records, already cut to the as-of
/// time and in the order they apply under `basis` (ADR-222 A7). One kind is built,
/// `fact_before_step` (A7.3): a fact recorded before an act of a step its `facts` entry is
/// recorded after, one finding per unit of the step out of order.
pub(crate) fn check_operation(
    definition: &OperationType,
    step_types: &HashMap<String, StepType>,
    records: &[Applied],
    basis: &str,
) -> Result<Vec<Value>, String> {
    let ordered: Vec<&FactField> = definition
        .facts
        .iter()
        .flatten()
        .filter(|entry| entry.after.is_some())
        .collect();
    if ordered.is_empty() {
        return Ok(Vec::new());
    }
    let Evaluated { state, evals, .. } = evaluate_steps(definition, step_types, records)?;
    let place: HashMap<i64, usize> = records
        .iter()
        .enumerate()
        .map(|(index, record)| (record.sequence, index))
        .collect();
    let mut findings = Vec::new();
    for (index, record) in records.iter().enumerate() {
        let Payload::Fact {
            field, identity, ..
        } = &record.payload
        else {
            continue;
        };
        let about = identity.as_ref().map(Identity::reference);
        for entry in &ordered {
            let declared = entry.field == *field
                && match (&entry.slot, &about) {
                    (None, None) => true,
                    (Some(slot), Some(about)) => state.is_bound(slot, about),
                    _ => false,
                };
            if !declared {
                continue;
            }
            for step in entry.after.iter().flatten() {
                let (Some(eval), Some(step_type)) = (evals.get(step), step_types.get(step)) else {
                    return Err(format!("step {step} is missing from its type"));
                };
                let repeats = definition
                    .slot(&step_type.by)
                    .is_some_and(|slot| slot.repeats);
                // A fact about an identity bound to the slot the step is asked per is compared
                // with that identity's unit alone, any other fact with every asked unit. A unit
                // a rule skips or does not activate is not compared.
                let own = about
                    .as_deref()
                    .filter(|about| state.is_bound(&step_type.by, about));
                for unit in eval.units.iter().filter(|unit| unit.asked == Asked::Yes) {
                    let unit_ref = unit.identity.as_ref().map(Identity::reference);
                    if own.is_some_and(|own| unit_ref.as_deref() != Some(own)) {
                        continue;
                    }
                    // The unit's act, matched to the unit as the frontier matches it.
                    let earliest = state
                        .unit_act(step, unit_ref.as_deref(), repeats)
                        .and_then(|act| place.get(&act.sequence).copied());
                    if earliest.is_some_and(|at| at < index) {
                        continue;
                    }
                    let act = earliest.map(|at| {
                        let act = &records[at];
                        json!({
                            "sequence": act.sequence,
                            "observed_at": crate::pack::format_time(act.observed_us),
                            "basis": basis,
                            "recorded_by": act.recorded_by,
                        })
                    });
                    let mut finding = json!({
                        "kind": "fact_before_step",
                        "field": field,
                        "fact": {
                            "key": record.key,
                            "sequence": record.sequence,
                            "observed_at": crate::pack::format_time(record.observed_us),
                            "recorded_by": record.recorded_by,
                        },
                        "step": step,
                        "act": act,
                    });
                    if let Some(identity) = &unit.identity {
                        finding["identity"] = json!(identity);
                    }
                    findings.push(finding);
                }
            }
        }
    }
    Ok(findings)
}

#[cfg(test)]
mod unit_act_tests {
    use super::*;

    fn person(key: &str) -> Identity {
        Identity {
            kind: "person".to_owned(),
            key: key.to_owned(),
            label: None,
            entity_id: None,
        }
    }

    /// A state holding acts of one step `sign`, in the order given, each `(identity key,
    /// sequence, voided)`.
    fn signed(held: &[(Option<&str>, i64, bool)]) -> State {
        let mut state = State::default();
        state.acts.insert(
            "sign".to_owned(),
            held.iter()
                .map(|(key, sequence, voided)| ActHeld {
                    identity: key.map(person),
                    sequence: *sequence,
                    voided_by: voided.then_some(99),
                })
                .collect(),
        );
        state
    }

    fn matched(state: &State, unit: Option<&str>, repeats: bool) -> Option<i64> {
        let unit = unit.map(|key| person(key).reference());
        state
            .unit_act("sign", unit.as_deref(), repeats)
            .map(|act| act.sequence)
    }

    #[test]
    fn a_repeating_slot_takes_only_an_act_naming_its_identity() {
        let state = signed(&[
            (None, 1, false),
            (Some("b"), 2, false),
            (Some("a"), 3, false),
        ]);
        assert_eq!(matched(&state, Some("a"), true), Some(3));
        assert_eq!(matched(&state, Some("c"), true), None);
    }

    #[test]
    fn a_slot_that_does_not_repeat_takes_the_first_act_naming_its_identity_or_none() {
        let state = signed(&[
            (Some("b"), 1, false),
            (Some("a"), 2, false),
            (None, 3, false),
        ]);
        assert_eq!(matched(&state, Some("a"), false), Some(2));
        let state = signed(&[
            (Some("b"), 1, false),
            (None, 2, false),
            (Some("a"), 3, false),
        ]);
        assert_eq!(matched(&state, Some("a"), false), Some(2));
        let state = signed(&[(Some("b"), 1, false)]);
        assert_eq!(matched(&state, Some("a"), false), None);
    }

    #[test]
    fn a_unit_with_no_identity_takes_the_first_act_in_the_order_records_apply() {
        // Under the observed basis records apply in observed order, so a later sequence can
        // apply first.
        let state = signed(&[(Some("b"), 7, false), (None, 4, false)]);
        assert_eq!(matched(&state, None, false), Some(7));
        assert_eq!(matched(&state, None, true), Some(7));
    }

    #[test]
    fn a_voided_act_is_never_taken() {
        let state = signed(&[(Some("a"), 1, true), (None, 2, true), (Some("a"), 3, false)]);
        assert_eq!(matched(&state, Some("a"), true), Some(3));
        assert_eq!(matched(&state, Some("a"), false), Some(3));
        assert_eq!(matched(&state, None, false), Some(3));
    }
}

#[cfg(test)]
mod missing_sought_tests {
    use super::*;

    #[test]
    fn reads_only_the_top_level_input_missing_items() {
        let nested = json!({"kind": INPUT_MISSING, "field": "nested", "slot": "x"});
        let view = json!({
            "items": [
                {"kind": INPUT_MISSING, "field": "income", "slot": "applicant", "identity": nested},
                {"kind": INPUT_MISSING, "field": "channel"},
                {"kind": "act_owed", "field": "not-an-input"},
            ],
            "groups": [{"supplier": {"slot": "office"}, "items": [
                {"kind": INPUT_MISSING, "field": "group-copy"}
            ]}],
            "not_asked": {"count": 1, "steps": [nested]},
        });
        let sought: Vec<_> = missing_sought(&view).into_iter().collect();
        assert_eq!(
            sought,
            vec![
                ("channel".to_owned(), None),
                ("income".to_owned(), Some("applicant".to_owned())),
            ]
        );
    }
}

#[cfg(test)]
mod reply_shape_tests {
    use super::*;

    const OF: &str = "forms.check of form-a revision r1";

    fn check(findings: Vec<Value>, requiring: Vec<Value>) -> FormCheck {
        let mut items = HashMap::new();
        items.insert(
            "line-1".to_owned(),
            json!({"id": "line-1", "necessity": "required"}),
        );
        FormCheck {
            form: "form-a".to_owned(),
            revision: "r1".to_owned(),
            items,
            findings,
            requiring,
            ..FormCheck::default()
        }
    }

    #[test]
    fn a_reply_naming_its_printed_lines_passes() {
        let findings = vec![
            json!({"kind": "missing", "lines": [{"id": "line-1"}]}),
            json!({"kind": "line_without_field", "line": {"id": "line-1"}}),
        ];
        let requiring = vec![json!({"line": "line-1"})];
        assert_eq!(check_findings(&check(findings, requiring)), Ok(()));
        let declared = json!({"form": {"id": "form-a", "revision": "r1"}});
        assert_eq!(subjects_revision("form-a", &declared), Ok(("form-a", "r1")));
    }

    #[test]
    fn a_subjects_reply_with_no_form_id_is_refused() {
        let declared = json!({"form": {"revision": "r1"}});
        assert_eq!(
            subjects_revision("form-a", &declared),
            Err("forms.subjects of form-a named no form_id".to_owned())
        );
    }

    #[test]
    fn a_subjects_reply_with_no_revision_is_refused() {
        let declared = json!({"form": {"id": "form-a"}});
        assert_eq!(
            subjects_revision("form-a", &declared),
            Err("forms.subjects of form-a named no revision".to_owned())
        );
    }

    #[test]
    fn a_missing_finding_with_no_lines_is_refused() {
        for finding in [
            json!({"kind": "missing"}),
            json!({"kind": "missing", "lines": []}),
        ] {
            assert_eq!(
                check_findings(&check(vec![finding], vec![])),
                Err(format!(
                    "{OF} listed a missing finding with no printed line"
                ))
            );
        }
    }

    #[test]
    fn a_line_without_field_finding_with_no_line_is_refused() {
        let finding = json!({"kind": "line_without_field"});
        assert_eq!(
            check_findings(&check(vec![finding], vec![])),
            Err(format!(
                "{OF} listed a line_without_field finding with no printed line"
            ))
        );
    }

    #[test]
    fn a_printed_line_with_no_id_is_refused() {
        let finding = json!({"kind": "missing", "lines": [{"label": "Owner"}]});
        assert_eq!(
            check_findings(&check(vec![finding], vec![])),
            Err(format!("{OF} listed a missing line with no id"))
        );
    }

    #[test]
    fn a_line_the_outline_does_not_print_is_refused() {
        let finding = json!({"kind": "missing", "lines": [{"id": "line-1"}, {"id": "line-9"}]});
        assert_eq!(
            check_findings(&check(vec![finding], vec![])),
            Err(format!(
                "{OF} listed line line-9, which the revision's outline does not print"
            ))
        );
    }

    #[test]
    fn a_requiring_line_with_no_line_id_is_refused() {
        let requiring = vec![json!({"about": "applicant"})];
        assert_eq!(
            check_findings(&check(vec![], requiring)),
            Err(format!("{OF} listed a requiring line with no line id"))
        );
    }

    /// A `forms.check` reply with every part the frontier reads.
    fn whole_reply() -> Value {
        json!({
            "findings": [
                {"kind": "missing", "lines": [{"id": "line-1"}]},
                {"kind": "rule_unmet", "form": "form-a"}
            ],
            "requiring": [{"line": "line-1", "asked": false}],
            "lines_not_asked": 2
        })
    }

    /// A whole reply with `key` given as `value`, or without `key` when `value` is none.
    fn with(key: &str, value: Option<Value>) -> Value {
        let mut reply = whole_reply();
        let parts = reply.as_object_mut().expect("the reply is an object");
        match value {
            Some(value) => parts.insert(key.to_owned(), value),
            None => parts.remove(key),
        };
        reply
    }

    /// `reply` read into a fresh check of form-a revision r1.
    fn read(reply: &Value) -> Result<FormCheck, String> {
        let mut read = check(vec![], vec![]);
        read_check_reply(&mut read, reply).map(|()| read)
    }

    /// The control: a whole reply is read, its other findings passed over.
    #[test]
    fn a_whole_check_reply_is_read() {
        let got = read(&whole_reply()).expect("a whole reply is read");
        assert_eq!(
            got.findings,
            vec![json!({"kind": "missing", "lines": [{"id": "line-1"}]})]
        );
        assert_eq!(
            got.requiring,
            vec![json!({"line": "line-1", "asked": false})]
        );
        assert_eq!(got.not_asked, 2);
        let mut empty = whole_reply();
        empty["findings"] = json!([]);
        empty["requiring"] = json!([]);
        empty["lines_not_asked"] = json!(0);
        assert!(
            read(&empty).is_ok(),
            "empty parts that are present are read"
        );
    }

    #[test]
    fn a_check_reply_with_no_findings_list_is_refused() {
        for findings in [None, Some(json!({})), Some(json!("none"))] {
            assert_eq!(
                read(&with("findings", findings)).map(|_| ()),
                Err(format!("{OF} gave no `findings` list"))
            );
        }
    }

    #[test]
    fn a_check_reply_with_no_requiring_list_is_refused() {
        for requiring in [None, Some(json!({"line": "line-1"})), Some(json!(null))] {
            assert_eq!(
                read(&with("requiring", requiring)).map(|_| ()),
                Err(format!("{OF} gave no `requiring` list"))
            );
        }
    }

    #[test]
    fn a_check_reply_with_no_lines_not_asked_count_is_refused() {
        for count in [None, Some(json!("2")), Some(json!(-1)), Some(json!(1.5))] {
            assert_eq!(
                read(&with("lines_not_asked", count)).map(|_| ()),
                Err(format!("{OF} gave no `lines_not_asked` count"))
            );
        }
    }

    #[test]
    fn a_requiring_entry_with_no_asked_flag_is_refused() {
        for entry in [
            json!({"line": "line-1"}),
            json!({"line": "line-1", "asked": "yes"}),
            json!({"line": "line-1", "asked": null}),
        ] {
            let reply = with(
                "requiring",
                Some(json!([{"line": "line-1", "asked": true}, entry])),
            );
            assert_eq!(
                read(&reply).map(|_| ()),
                Err(format!("{OF} listed a requiring line with no `asked` flag"))
            );
        }
    }
}
