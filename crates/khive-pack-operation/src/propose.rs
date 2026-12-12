//! A version 1 read from a trace group (ADR-222 A15.6, Amendment 23): its slots, its steps with
//! their order, requirements and products, its outcome, and the lines only part of the group
//! gives. Nothing here reads the store or the forms pack: the caller passes each operation of the
//! group with what the forms graph says of its document types and fields.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use serde_json::{json, Value};

use crate::definition::{canonical_json, fold, Refusal};
use crate::frontier::{Identity, IdentityKey, Payload};
use crate::trace::{
    change_groups, element_view, on_document_pairs, Element, TraceElement, TraceRecord,
};

/// What an act's `by` names: the role and qualifier of the binding of its slot, or a role given
/// alone, or neither.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum By {
    Binding(String, Option<String>),
    Role(String),
    Unknown,
}

/// A binding of one operation of the group, with the role and qualifier it carries.
#[derive(Debug, Clone)]
pub(crate) struct Bound {
    pub identity: Identity,
    pub role: Option<String>,
    pub qualifier: Option<String>,
}

/// What the forms graph says of an operation's document types and fields, each with the
/// declared source a line it states carries (A23.2). Fields are folded.
#[derive(Debug, Default, Clone)]
pub(crate) struct Forms {
    /// Per document type, the fields its current forms ask.
    pub asked: BTreeMap<String, BTreeMap<String, Value>>,
    /// Per field, the document types whose current forms state it.
    pub stated: BTreeMap<String, BTreeMap<String, Value>>,
    /// Per document type, the document types its requiring lines name.
    pub requiring: BTreeMap<String, BTreeMap<String, Value>>,
}

/// One operation of the group, as its trace read it.
pub(crate) struct Member<'a> {
    pub operation: &'a str,
    pub records: &'a [TraceRecord],
    pub elements: &'a [TraceElement],
    pub before: &'a [BTreeSet<usize>],
    pub pairs: &'a [(Element, Vec<Element>, usize)],
    pub bindings: Vec<Bound>,
    /// What each act record's `by` names, by the record's sequence.
    pub acts: HashMap<i64, By>,
    /// The observed time and sequence of the operation's first observation whose word means
    /// reached, in section 9's order.
    pub reached: Option<(i64, i64)>,
    pub forms: Forms,
}

/// A step of the candidate. Field names are as the records give them; the caller reads their
/// canonical names and value types.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Step {
    pub name: String,
    pub act: String,
    pub by: String,
    pub document_type: Option<String>,
    pub after: Vec<String>,
    pub outcome: bool,
    pub requires: Vec<(String, Option<String>)>,
    pub produces: Vec<(String, Option<String>, &'static str)>,
}

/// What [`build`] reads from a group.
#[derive(Debug)]
pub(crate) struct Built {
    /// The slots, in `define`'s grammar.
    pub slots: Vec<Value>,
    pub steps: Vec<Step>,
    /// One entry per line of the candidate, with the declared source where the forms graph
    /// states the line, and for an `after` read from acts on one document the pairs it was
    /// read from (A44.5).
    pub lines: Vec<(Value, Option<Value>, Option<Value>)>,
    /// The lines only some operations of the group give, with their count (A23.5).
    pub partial: Vec<Value>,
    /// The facts about an identity with no slot in version 1, with their count (A23.4).
    pub unbound: Vec<Value>,
    /// The products left out because the trace did not show the order their edge would add.
    pub order_not_observed: Vec<Value>,
}

/// A line of a step, as one operation gives it.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Line {
    After {
        step: String,
        after: String,
    },
    Requires {
        step: String,
        field: String,
        slot: Option<String>,
    },
    Produces {
        step: String,
        field: String,
        slot: Option<String>,
        class: &'static str,
    },
}

fn with_slot(mut view: Value, slot: &Option<String>) -> Value {
    if let Some(slot) = slot {
        view["slot"] = json!(slot);
    }
    view
}

impl Line {
    fn view(&self) -> Value {
        match self {
            Line::After { step, after } => json!({ "step": step, "after": after }),
            Line::Requires { step, field, slot } => {
                with_slot(json!({ "step": step, "requires": field }), slot)
            }
            Line::Produces {
                step,
                field,
                slot,
                class,
            } => with_slot(
                json!({ "step": step, "produces": field, "class": class }),
                slot,
            ),
        }
    }
}

type SlotKey = (String, Option<String>);

/// A slot's name: its role, then `:` and its qualifier when it has one (A23.3).
pub(crate) fn slot_name(role: &str, qualifier: Option<&str>) -> String {
    match qualifier {
        Some(qualifier) => format!("{role}:{qualifier}"),
        None => role.to_owned(),
    }
}

fn shown(element: &Element) -> String {
    let part = |value: &Option<String>| value.clone().unwrap_or_else(|| "null".to_owned());
    format!(
        "({}, {}, {})",
        part(&element.0),
        part(&element.1),
        part(&element.2)
    )
}

/// The canonical form of a sorted list of elements, the form the trace key digests (A15.4).
fn canonical(elements: &[Element]) -> String {
    let value = Value::Array(
        elements
            .iter()
            .map(|element| json!([element.0, element.1, element.2]))
            .collect(),
    );
    canonical_json(&value).unwrap_or_default()
}

fn sorted(indices: impl IntoIterator<Item = usize>, member: &Member<'_>) -> Vec<Element> {
    let mut elements: Vec<Element> = indices
        .into_iter()
        .map(|index| member.elements[index].element.clone())
        .collect();
    elements.sort();
    elements
}

/// The name of each element of `member` that has an act type, by its index (A23.3). `base` is
/// the name each such element takes before numbering, and `copies` how many times it appears.
fn step_names(
    member: &Member<'_>,
    base: &BTreeMap<Element, String>,
    copies: &BTreeMap<Element, usize>,
) -> BTreeMap<usize, String> {
    let count = member.elements.len();
    let mut names = BTreeMap::new();
    let mut numbered: BTreeMap<&Element, Vec<usize>> = BTreeMap::new();
    for (index, element) in member.elements.iter().enumerate() {
        let Some(name) = base.get(&element.element) else {
            continue;
        };
        if copies.get(&element.element).copied().unwrap_or(0) > 1 {
            numbered.entry(&element.element).or_default().push(index);
        } else {
            names.insert(index, name.clone());
        }
    }
    for (element, mut indices) in numbered {
        // Fewer elements before first; then the canonical form of the elements before; then
        // that of the elements after, directly or not, in this operation.
        let order = |index: usize| {
            let after = sorted(
                (0..count).filter(|later| member.before[*later].contains(&index)),
                member,
            );
            (
                member.before[index].len(),
                canonical(&sorted(member.before[index].iter().copied(), member)),
                canonical(&after),
            )
        };
        indices.sort_by_key(|index| order(*index));
        for (place, index) in indices.into_iter().enumerate() {
            names.insert(index, format!("{}#{}", base[element], place + 1));
        }
    }
    names
}

/// The name each element with an act type takes before numbering: its act type, then `@` and
/// its document type where two such elements share an act type, then `@` and its role where they
/// still share one (A23.3).
fn base_names(elements: &BTreeSet<Element>) -> BTreeMap<Element, String> {
    let mut names = BTreeMap::new();
    for element in elements {
        let Some(act) = &element.0 else {
            continue;
        };
        let same_act: Vec<&Element> = elements
            .iter()
            .filter(|other| other.0 == element.0)
            .collect();
        let mut name = act.clone();
        if same_act.len() > 1 {
            if let Some(document_type) = &element.1 {
                name.push('@');
                name.push_str(document_type);
            }
            if same_act.iter().filter(|other| other.1 == element.1).count() > 1 {
                if let Some(role) = &element.2 {
                    name.push('@');
                    name.push_str(role);
                }
            }
        }
        names.insert(element.clone(), name);
    }
    names
}

/// The lines one operation gives, under its own numbering, each with the declared source the
/// forms graph gives it, and the facts about identities with no slot.
struct Given {
    lines: BTreeMap<Line, Option<Value>>,
    unbound: BTreeSet<(String, String)>,
}

fn given(
    member: &Member<'_>,
    names: &BTreeMap<usize, String>,
    slots: &BTreeMap<SlotKey, String>,
) -> Given {
    let (group, _) = change_groups(member.records);
    let by_sequence: HashMap<i64, usize> = member
        .records
        .iter()
        .enumerate()
        .map(|(index, record)| (record.sequence, index))
        .collect();
    let mut lines: BTreeMap<Line, Option<Value>> = BTreeMap::new();
    let mut unbound = BTreeSet::new();
    for (&index, name) in names {
        let element = &member.elements[index];
        let document_type = element.element.1.as_deref();
        // after: the steps directly before this one among the elements with an act type.
        let acts_before: BTreeSet<usize> = member.before[index]
            .iter()
            .copied()
            .filter(|earlier| names.contains_key(earlier))
            .collect();
        let through: BTreeSet<usize> = acts_before
            .iter()
            .flat_map(|earlier| member.before[*earlier].iter().copied())
            .collect();
        for earlier in acts_before.difference(&through) {
            let declared = document_type.and_then(|later| {
                let earlier = member.elements[*earlier].element.1.as_deref()?;
                member.forms.requiring.get(later)?.get(earlier).cloned()
            });
            lines.insert(
                Line::After {
                    step: name.clone(),
                    after: names[earlier].clone(),
                },
                declared,
            );
        }
        // requires and produces: the facts of the act's change group (A23.4).
        let Some(&at) = by_sequence.get(&element.sequence) else {
            continue;
        };
        if member.records[at].change.is_none() {
            continue;
        }
        let in_change: Vec<&TraceRecord> = member
            .records
            .iter()
            .enumerate()
            .filter(|(other, _)| group[*other] == group[at])
            .map(|(_, record)| record)
            .collect();
        let documents: BTreeSet<&str> = in_change
            .iter()
            .filter_map(|record| match &record.payload {
                Payload::Document { document_type, .. } => Some(document_type.as_str()),
                _ => None,
            })
            .collect();
        let asked = document_type.and_then(|held| member.forms.asked.get(held));
        for record in &in_change {
            let Payload::Fact {
                field, identity, ..
            } = &record.payload
            else {
                continue;
            };
            let folded = fold(field);
            let about: Vec<Option<String>> = match identity {
                None => vec![None],
                Some(identity) => {
                    let held: BTreeSet<String> = member
                        .bindings
                        .iter()
                        .filter(|bound| bound.identity.identity_key() == identity.identity_key())
                        .filter_map(|bound| {
                            let role = bound.role.clone()?;
                            slots.get(&(role, bound.qualifier.clone())).cloned()
                        })
                        .collect();
                    if held.is_empty() {
                        unbound.insert((field.clone(), identity.kind.clone()));
                        continue;
                    }
                    held.into_iter().map(Some).collect()
                }
            };
            let stated = member.forms.stated.get(&folded);
            for slot in about {
                if let Some(declared) = asked.and_then(|asked| asked.get(&folded)) {
                    lines.insert(
                        Line::Requires {
                            step: name.clone(),
                            field: folded.clone(),
                            slot,
                        },
                        Some(declared.clone()),
                    );
                    continue;
                }
                let read_from = stated.and_then(|stated| {
                    documents.iter().find_map(|held| stated.get(*held).cloned())
                });
                let (class, declared) = match read_from {
                    Some(declared) => ("read", Some(declared)),
                    None => (
                        "stated",
                        document_type
                            .and_then(|held| stated.and_then(|stated| stated.get(held)).cloned()),
                    ),
                };
                lines.insert(
                    Line::Produces {
                        step: name.clone(),
                        field: folded.clone(),
                        slot,
                        class,
                    },
                    declared,
                );
            }
        }
    }
    Given { lines, unbound }
}

/// The name of the outcome element of `member` (A15.6): that of its last act, in section 9's
/// order, before its first observation whose word means reached.
fn outcome(member: &Member<'_>, names: &BTreeMap<usize, String>) -> Option<String> {
    let reached = member.reached?;
    names
        .iter()
        .filter(|(index, _)| {
            let element = &member.elements[**index];
            (element.observed_us, element.sequence) < reached
        })
        .max_by_key(|(index, _)| {
            let element = &member.elements[**index];
            (element.observed_us, element.sequence)
        })
        .map(|(_, name)| name.clone())
}

fn refused(code: &'static str, key: &str, detail: String) -> Refusal {
    Refusal::new(code, format!("trace group {key}: {detail}"))
}

/// Build version 1 from the operations of the trace group `key` (A15.6, Amendment 23).
pub(crate) fn build(key: &str, members: &[Member<'_>]) -> Result<Built, Refusal> {
    let Some(first) = members.first() else {
        return Err(refused(
            "trace_unknown",
            key,
            "no operation is in the group".into(),
        ));
    };
    let n = members.len();

    // Slots: one per role and qualifier among the bindings whose role an element carries.
    let roles: BTreeSet<&str> = first
        .pairs
        .iter()
        .filter_map(|(element, _, _)| element.2.as_deref())
        .collect();
    let mut kinds: BTreeMap<SlotKey, BTreeSet<String>> = BTreeMap::new();
    let mut bound_in: BTreeMap<SlotKey, usize> = BTreeMap::new();
    let mut repeating: BTreeSet<SlotKey> = BTreeSet::new();
    for member in members {
        let mut held: BTreeMap<SlotKey, BTreeSet<IdentityKey>> = BTreeMap::new();
        for bound in &member.bindings {
            let Some(role) = bound.role.as_deref().filter(|role| roles.contains(role)) else {
                continue;
            };
            let slot = (role.to_owned(), bound.qualifier.clone());
            kinds
                .entry(slot.clone())
                .or_default()
                .insert(bound.identity.kind.clone());
            held.entry(slot)
                .or_default()
                .insert(bound.identity.identity_key());
        }
        for (slot, identities) in held {
            if identities.len() > 1 {
                repeating.insert(slot.clone());
            }
            *bound_in.entry(slot).or_default() += 1;
        }
    }
    let mut slots: BTreeMap<SlotKey, String> = BTreeMap::new();
    let mut slot_views = Vec::new();
    for ((role, qualifier), held) in &kinds {
        if held.len() > 1 {
            return Err(refused(
                "slot_kind_mixed",
                key,
                format!(
                    "the bindings of role {role:?}{} carry the kinds {}; split the group so each role and qualifier binds one kind",
                    qualifier
                        .as_deref()
                        .map(|qualifier| format!(" and qualifier {qualifier:?}"))
                        .unwrap_or_default(),
                    held.iter().cloned().collect::<Vec<_>>().join(", ")
                ),
            ));
        }
        let slot = (role.clone(), qualifier.clone());
        let name = slot_name(role, qualifier.as_deref());
        let mut view = json!({
            "name": name,
            "role": role,
            "kind": held.iter().next(),
            "repeats": repeating.contains(&slot),
            "required": bound_in.get(&slot).copied().unwrap_or(0) == n,
        });
        if let Some(qualifier) = qualifier {
            view["qualifier"] = json!(qualifier);
        }
        slot_views.push(view);
        slots.insert(slot, name);
    }

    // Steps: one per element with an act type, named once for the group.
    let act_elements: BTreeSet<Element> = first
        .pairs
        .iter()
        .map(|(element, _, _)| element.clone())
        .filter(|element| element.0.is_some())
        .collect();
    let base = base_names(&act_elements);
    let mut copies: BTreeMap<Element, usize> = BTreeMap::new();
    for (element, _, _) in first.pairs {
        if element.0.is_some() {
            *copies.entry(element.clone()).or_default() += 1;
        }
    }
    let named: Vec<BTreeMap<usize, String>> = members
        .iter()
        .map(|member| step_names(member, &base, &copies))
        .collect();

    // Each step's slot: the one the acts of its element take in every operation.
    let mut steps: BTreeMap<String, Step> = BTreeMap::new();
    for (member, names) in members.iter().zip(&named) {
        for (index, name) in names {
            let element = &member.elements[*index];
            let by = match member.acts.get(&element.sequence) {
                Some(By::Binding(role, qualifier)) => {
                    slots.get(&(role.clone(), qualifier.clone())).cloned()
                }
                Some(By::Role(role)) => slots.get(&(role.clone(), None)).cloned(),
                Some(By::Unknown) | None => None,
            };
            let unresolved = || {
                refused(
                    "slot_unresolved",
                    key,
                    format!(
                        "the acts of element {} are not performed by one slot across the group; give each the same role and qualifier, or split the group",
                        shown(&element.element)
                    ),
                )
            };
            let by = by.ok_or_else(unresolved)?;
            match steps.get(name) {
                Some(step) if step.by != by => return Err(unresolved()),
                Some(_) => {}
                None => {
                    steps.insert(
                        name.clone(),
                        Step {
                            name: name.clone(),
                            act: element.element.0.clone().unwrap_or_default(),
                            by,
                            document_type: element.element.1.clone(),
                            after: Vec::new(),
                            outcome: false,
                            requires: Vec::new(),
                            produces: Vec::new(),
                        },
                    );
                }
            }
        }
    }

    // The outcome: every operation's must be the same step.
    let mut outcomes: BTreeMap<String, usize> = BTreeMap::new();
    for (member, names) in members.iter().zip(&named) {
        match outcome(member, names) {
            Some(name) => *outcomes.entry(name).or_default() += 1,
            None => {
                return Err(refused(
                    "no_outcome",
                    key,
                    format!(
                        "operation {} has no act before an observation whose word means reached",
                        member.operation
                    ),
                ))
            }
        }
    }
    if outcomes.len() > 1 {
        return Err(refused(
            "outcome_mixed",
            key,
            format!(
                "the operations end on different steps ({}); name one",
                outcomes
                    .iter()
                    .map(|(name, count)| format!("{name}: {count}"))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        ));
    }
    let outcome_step = outcomes.into_keys().next().unwrap_or_default();

    // Lines: those every operation gives go into the candidate (A23.5).
    let mut counts: BTreeMap<Line, usize> = BTreeMap::new();
    let mut declared: BTreeMap<Line, Value> = BTreeMap::new();
    let mut unbound: BTreeMap<(String, String), usize> = BTreeMap::new();
    for (member, names) in members.iter().zip(&named) {
        let read = given(member, names, &slots);
        for (line, source) in read.lines {
            if let Some(source) = source {
                declared.entry(line.clone()).or_insert(source);
            }
            *counts.entry(line).or_default() += 1;
        }
        for fact in read.unbound {
            *unbound.entry(fact).or_default() += 1;
        }
    }
    let mut kept: BTreeSet<Line> = BTreeSet::new();
    let mut partial = Vec::new();
    for (line, count) in &counts {
        if *count == n {
            kept.insert(line.clone());
        } else {
            let mut view = line.view();
            view["count"] = json!(count);
            view["of"] = json!(n);
            partial.push(view);
        }
    }

    // A product whose derived edge the trace did not show is left out (A23.4).
    let mut order_not_observed = Vec::new();
    let products: Vec<Line> = kept
        .iter()
        .filter(|line| matches!(line, Line::Produces { .. }))
        .cloned()
        .collect();
    for product in products {
        let Line::Produces {
            step: producer,
            field,
            slot,
            class,
        } = &product
        else {
            continue;
        };
        let requirers: Vec<String> = kept
            .iter()
            .filter_map(|line| match line {
                Line::Requires {
                    step,
                    field: needed,
                    slot: about,
                } if step != producer && fold(needed) == fold(field) && about == slot => {
                    Some(step.clone())
                }
                _ => None,
            })
            .collect();
        let mut dropped = false;
        for requirer in requirers {
            let shown_in_every = members.iter().zip(&named).all(|(member, names)| {
                let index_of = |wanted: &str| {
                    names
                        .iter()
                        .find(|(_, name)| name.as_str() == wanted)
                        .map(|(index, _)| *index)
                };
                match (index_of(producer), index_of(&requirer)) {
                    (Some(earlier), Some(later)) => member.before[later].contains(&earlier),
                    _ => false,
                }
            });
            if !shown_in_every {
                dropped = true;
                let mut view = json!({
                    "step": producer,
                    "produces": field,
                    "class": class,
                    "required_by": requirer,
                    "reason": "order_not_observed",
                });
                if let Some(slot) = slot {
                    view["slot"] = json!(slot);
                }
                order_not_observed.push(view);
            }
        }
        if dropped {
            kept.remove(&product);
        }
    }

    // Acts on one document (A44.5): a pair every operation of the group orders by observed
    // time places its earlier element's step in the `after` of its later element's step, when no
    // element the pairs place between them and the trace order does not already give it. A
    // group of one operation gives no pair.
    let mut on_document: BTreeMap<Line, Value> = BTreeMap::new();
    if n >= 2 {
        let mut pairs: Option<BTreeSet<(Element, Element)>> = None;
        for member in members {
            let held = on_document_pairs(member.elements);
            pairs = Some(match pairs {
                None => held,
                Some(pairs) => pairs.intersection(&held).cloned().collect(),
            });
        }
        let pairs = pairs.unwrap_or_default();
        let intermediates = Intermediates::new(&pairs);
        for (earlier, later) in &pairs {
            let (Some(step), Some(after)) = (base.get(later), base.get(earlier)) else {
                continue;
            };
            let between = intermediates.between(earlier, later);
            let traced = members.iter().all(|member| {
                let index_of = |wanted: &Element| {
                    member
                        .elements
                        .iter()
                        .position(|held| &held.element == wanted)
                };
                match (index_of(earlier), index_of(later)) {
                    (Some(earlier), Some(later)) => member.before[later].contains(&earlier),
                    _ => false,
                }
            });
            if between || traced {
                continue;
            }
            let line = Line::After {
                step: step.clone(),
                after: after.clone(),
            };
            kept.insert(line.clone());
            on_document.insert(
                line,
                json!([{ "earlier": element_view(earlier), "later": element_view(later) }]),
            );
        }
    }

    let mut lines: Vec<(Value, Option<Value>, Option<Value>)> = Vec::new();
    for name in slots.values() {
        lines.push((json!({ "slot": name }), None, None));
    }
    for step in steps.values_mut() {
        step.outcome = step.name == outcome_step;
        lines.push((json!({ "step": step.name }), None, None));
    }
    for line in &kept {
        match line {
            Line::After { step, after } => {
                if let Some(held) = steps.get_mut(step) {
                    held.after.push(after.clone());
                }
            }
            Line::Requires { step, field, slot } => {
                if let Some(held) = steps.get_mut(step) {
                    held.requires.push((field.clone(), slot.clone()));
                }
            }
            Line::Produces {
                step,
                field,
                slot,
                class,
            } => {
                if let Some(held) = steps.get_mut(step) {
                    held.produces.push((field.clone(), slot.clone(), *class));
                }
            }
        }
        lines.push((
            line.view(),
            declared.get(line).cloned(),
            on_document.get(line).cloned(),
        ));
    }
    lines.push((json!({ "outcome": outcome_step }), None, None));

    Ok(Built {
        slots: slot_views,
        steps: steps.into_values().collect(),
        lines,
        partial,
        unbound: unbound
            .into_iter()
            .map(|((field, kind), count)| json!({ "field": field, "kind": kind, "count": count, "of": n }))
            .collect(),
        order_not_observed,
    })
}

/// Of pairs `(earlier, later)`, whether some element `t` has both `(earlier, t)` and
/// `(t, later)` among them. Each element's successors are a row of bits over the elements the
/// pairs name, and the elements reached through them are the union of their rows, so a pair is
/// answered from one row and never by a scan of every pair.
struct Intermediates<'a> {
    index: BTreeMap<&'a Element, usize>,
    through: Vec<Vec<u64>>,
}

impl<'a> Intermediates<'a> {
    fn new(pairs: &'a BTreeSet<(Element, Element)>) -> Self {
        let named: BTreeSet<&Element> = pairs
            .iter()
            .flat_map(|(earlier, later)| [earlier, later])
            .collect();
        let index: BTreeMap<&Element, usize> = named
            .into_iter()
            .enumerate()
            .map(|(at, element)| (element, at))
            .collect();
        let words = index.len().div_ceil(64);
        let mut successors = vec![vec![0u64; words]; index.len()];
        for (earlier, later) in pairs {
            let later = index[later];
            successors[index[earlier]][later / 64] |= 1 << (later % 64);
        }
        let through = successors
            .iter()
            .map(|row| {
                let mut reached = vec![0u64; words];
                for (word, bits) in row.iter().enumerate() {
                    let mut bits = *bits;
                    while bits != 0 {
                        let next = word * 64 + bits.trailing_zeros() as usize;
                        bits &= bits - 1;
                        for (into, from) in reached.iter_mut().zip(&successors[next]) {
                            *into |= *from;
                        }
                    }
                }
                reached
            })
            .collect();
        Self { index, through }
    }

    fn between(&self, earlier: &Element, later: &Element) -> bool {
        match (self.index.get(earlier), self.index.get(later)) {
            (Some(&earlier), Some(&later)) => {
                (self.through[earlier][later / 64] >> (later % 64)) & 1 == 1
            }
            _ => false,
        }
    }
}

#[cfg(test)]
#[path = "propose_tests.rs"]
mod tests;
