//! Traces of operations (ADR-222 A15.4, Amendment 20): the elements an operation's records
//! give, the partial order between them, and the key that names that order. Nothing here reads
//! the store: the caller passes the records, the pinned version of a typed operation and what
//! each document type needs.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use serde_json::{json, Value};

use crate::definition::{canonical_json, digest, OperationType, Refusal, StepType};
use crate::frontier::{Identity, Payload, Placed};
use crate::graph::definition_key;

/// An element: its act type, document type and role, each possibly none (A15.4). None is a
/// value of its own: it differs from every name (A20.2).
pub(crate) type Element = (Option<String>, Option<String>, Option<String>);

// One record call takes up to 1000 items, while an operation can receive further calls.
pub(crate) const MAX_TRACE_ELEMENTS: usize = 1024;

pub(crate) fn check_element_count(count: usize) -> Result<(), Refusal> {
    if count > MAX_TRACE_ELEMENTS {
        return Err(Refusal::new(
            "trace_too_many_elements",
            format!("trace has {count} elements; one trace orders at most {MAX_TRACE_ELEMENTS}"),
        ));
    }
    Ok(())
}

/// Whether the act and document records an observation sent back stay in the trace (A15.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Voided {
    Keep,
    Drop,
}

impl Voided {
    pub fn parse(raw: Option<&str>) -> Result<Self, String> {
        match raw {
            None | Some("keep") => Ok(Self::Keep),
            Some("drop") => Ok(Self::Drop),
            Some(other) => Err(format!("voided must be keep or drop, got {other:?}")),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Keep => "keep",
            Self::Drop => "drop",
        }
    }
}

/// A record as the trace reads it.
pub(crate) struct TraceRecord {
    pub sequence: i64,
    pub observed_us: i64,
    pub recorded_us: i64,
    pub key: String,
    /// The `change` key the record was written with (A15.3), kept in its bytes.
    pub change: Option<String>,
    pub payload: Payload,
}

/// The pinned version of a typed operation: its type and the step type of each of its steps.
pub(crate) struct TypedSteps<'a> {
    pub definition: &'a OperationType,
    pub step_types: &'a HashMap<String, StepType>,
    /// The sequence of the typing record that typed an operation opened with no type (A15.9):
    /// the records before it are read as an operation with no type reads them. None for an
    /// operation opened with a type.
    pub from: Option<i64>,
}

impl TypedSteps<'_> {
    /// Whether the record at `sequence` is read against the version.
    fn reads(&self, sequence: i64) -> bool {
        self.from.is_none_or(|from| sequence > from)
    }
}

/// The version a record is read against: none for a record written before the typing record of
/// an operation typed afterwards.
fn typed_at<'a>(
    typed: Option<&'a TypedSteps<'a>>,
    record: &TraceRecord,
) -> Option<&'a TypedSteps<'a>> {
    typed.filter(|typed| typed.reads(record.sequence))
}

/// One element of a trace, with the record it is read from and the names of the fields that
/// had a value before it and after it (A20.1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TraceElement {
    pub element: Element,
    pub sequence: i64,
    pub observed_us: i64,
    /// The document record the element's act names by `document` (A44.5): none for a document
    /// element and for an act that names only a document type.
    pub document: Option<String>,
    pub fields_before: BTreeSet<String>,
    pub fields_after: BTreeSet<String>,
}

/// The elements of an operation's records, before their order is read.
#[derive(Debug, Default)]
pub(crate) struct Read {
    /// In section 9's order: observed time, then sequence.
    pub elements: Vec<TraceElement>,
    /// The sequences of the act and document records an observation's `about` names. Under
    /// `voided=drop` these are the records left out.
    pub sent_back: Vec<i64>,
    /// Whether a record states an observed time earlier than that of a record written before
    /// it, so that a stated time and not the order of recording set the trace.
    pub reordered: bool,
}

/// The role a binding of `slot` carries on a typed operation: the slot's role, and none for a
/// slot given by a relation (A1.2, A20.2).
fn slot_role(definition: &OperationType, slot: &str) -> Option<String> {
    definition
        .slot(slot)
        .filter(|slot| slot.defined_by.is_none())
        .and_then(|slot| slot.role.clone())
}

fn shown(value: Option<&str>) -> String {
    value.map_or_else(|| "none".to_owned(), |value| format!("{value:?}"))
}

fn listed<'a>(values: impl IntoIterator<Item = Option<&'a str>>) -> String {
    values.into_iter().map(shown).collect::<Vec<_>>().join(", ")
}

/// The one role among `roles`, none when there is none, and `trace_role_ambiguous` when they
/// give more than one (A20.2).
fn one_role(
    operation: &str,
    sequence: i64,
    roles: BTreeSet<Option<String>>,
) -> Result<Option<String>, Refusal> {
    if roles.len() > 1 {
        return Err(Refusal::new(
            "trace_role_ambiguous",
            format!(
                "operation {operation} record {sequence} reads the roles {}; a trace element has one role",
                listed(roles.iter().map(Option::as_deref))
            ),
        ));
    }
    Ok(roles.into_iter().next().flatten())
}

/// The element of an act on a typed operation (A20.3): read from the step type of each step it
/// was placed on, which must give one act type, one document type and one role.
fn typed_act(
    operation: &str,
    record: &TraceRecord,
    typed: &TypedSteps<'_>,
) -> Result<Element, Refusal> {
    let steps = record.payload.act_steps();
    let mut read: Vec<&StepType> = Vec::with_capacity(steps.len());
    for step in &steps {
        let step_type = typed
            .definition
            .steps
            .iter()
            .any(|held| held.name == *step)
            .then(|| typed.step_types.get(*step))
            .flatten();
        let Some(step_type) = step_type else {
            return Err(Refusal::new(
                "trace_step_unknown",
                format!(
                    "operation {operation} record {} is an act of step {step:?}, which version {} of {} does not give",
                    record.sequence, typed.definition.version, typed.definition.id
                ),
            ));
        };
        read.push(step_type);
    }
    if read.is_empty() {
        return Err(Refusal::new(
            "trace_step_unknown",
            format!(
                "operation {operation} record {} is an act placed on no step of {}",
                record.sequence, typed.definition.id
            ),
        ));
    }
    let act_types: BTreeSet<&str> = read.iter().map(|step| step.act.as_str()).collect();
    if act_types.len() > 1 {
        return Err(Refusal::new(
            "trace_act_type_ambiguous",
            format!(
                "operation {operation} record {} is placed on steps of the act types {}; a trace element has one act type",
                record.sequence,
                listed(act_types.iter().map(|act| Some(*act)))
            ),
        ));
    }
    let document_types: BTreeSet<Option<&str>> = read
        .iter()
        .map(|step| step.document_type.as_deref())
        .collect();
    if document_types.len() > 1 {
        return Err(Refusal::new(
            "trace_document_type_ambiguous",
            format!(
                "operation {operation} record {} is placed on steps of the document types {}; a trace element has one document type",
                record.sequence,
                listed(document_types.iter().copied())
            ),
        ));
    }
    let roles = read
        .iter()
        .map(|step| slot_role(typed.definition, &step.by))
        .collect();
    let role = one_role(operation, record.sequence, roles)?;
    Ok((
        act_types.into_iter().next().map(str::to_owned),
        document_types
            .into_iter()
            .next()
            .flatten()
            .map(str::to_owned),
        role,
    ))
}

/// The act and document records an observation's `about` names (A15.3), by index.
fn sent_back_records(records: &[TraceRecord]) -> HashSet<usize> {
    let about: HashSet<&str> = records
        .iter()
        .filter_map(|record| match &record.payload {
            Payload::Observation {
                about: Some(keys), ..
            } => Some(keys),
            _ => None,
        })
        .flatten()
        .map(String::as_str)
        .collect();
    records
        .iter()
        .enumerate()
        .filter(|(_, record)| {
            matches!(
                record.payload,
                Payload::Act { .. } | Payload::Document { .. }
            ) && about.contains(record.key.as_str())
        })
        .map(|(index, _)| index)
        .collect()
}

/// The document type of each document record, by its caller key.
fn document_types(records: &[TraceRecord]) -> HashMap<&str, &str> {
    records
        .iter()
        .filter_map(|record| match &record.payload {
            Payload::Document { document_type, .. } => {
                Some((record.key.as_str(), document_type.as_str()))
            }
            _ => None,
        })
        .collect()
}

/// The change group of each record, by its index in `records`, and how many groups there are
/// (A20.1). Read in sequence, a record with a change key joins the record written just before it
/// when that one carries the same key and the same recorded time.
pub(crate) fn change_groups(records: &[TraceRecord]) -> (Vec<usize>, usize) {
    let mut by_sequence: Vec<usize> = (0..records.len()).collect();
    by_sequence.sort_by_key(|&index| records[index].sequence);
    let mut group = vec![0usize; records.len()];
    let mut groups = 0usize;
    let mut previous: Option<&TraceRecord> = None;
    for &index in &by_sequence {
        let record = &records[index];
        let joins = previous.is_some_and(|held| {
            record.change.is_some()
                && held.change == record.change
                && held.recorded_us == record.recorded_us
        });
        if !joins {
            groups += 1;
        }
        group[index] = groups - 1;
        previous = Some(record);
    }
    (group, groups)
}

/// The elements of an operation's records (A15.4, Amendment 20). `records` may come in any
/// order. The element bound is checked first; otherwise the first record in section 9's order
/// that `trace` refuses is the refusal.
pub(crate) fn read(
    operation: &str,
    records: &[TraceRecord],
    typed: Option<&TypedSteps<'_>>,
    voided: Voided,
) -> Result<Read, Refusal> {
    let sent_back = sent_back_records(records);
    let kept = |index: usize| voided == Voided::Keep || !sent_back.contains(&index);

    // Only kept acts name documents. A document named solely by a dropped act gives an
    // element of its own when it is kept.
    let named: HashSet<&str> = records
        .iter()
        .enumerate()
        .filter(|(index, _)| kept(*index))
        .filter_map(|(_, record)| match &record.payload {
            Payload::Act {
                document: Some(key),
                ..
            } => Some(key.as_str()),
            _ => None,
        })
        .collect();
    let element_count = records
        .iter()
        .enumerate()
        .filter(|(index, record)| {
            kept(*index)
                && match &record.payload {
                    Payload::Act { .. } => true,
                    Payload::Document { .. } => !named.contains(record.key.as_str()),
                    _ => false,
                }
        })
        .count();
    check_element_count(element_count)?;

    let (group, groups) = change_groups(records);
    let mut by_sequence: Vec<usize> = (0..records.len()).collect();
    by_sequence.sort_by_key(|&index| records[index].sequence);
    let mut latest_observed: Option<i64> = None;
    let mut reordered = false;
    for &index in &by_sequence {
        let record = &records[index];
        if latest_observed.is_some_and(|latest| record.observed_us < latest) {
            reordered = true;
        }
        latest_observed = Some(
            latest_observed.map_or(record.observed_us, |latest| latest.max(record.observed_us)),
        );
    }

    // Section 9's order, and where each change group starts and ends in it.
    let mut order: Vec<usize> = (0..records.len()).collect();
    order.sort_by_key(|&index| (records[index].observed_us, records[index].sequence));
    let mut place = vec![0usize; records.len()];
    for (position, &index) in order.iter().enumerate() {
        place[index] = position;
    }
    let mut first = vec![usize::MAX; groups];
    let mut end = vec![0usize; groups];
    for index in 0..records.len() {
        let at = group[index];
        first[at] = first[at].min(place[index]);
        end[at] = end[at].max(place[index]);
    }

    // Where each field first had a value, and the fields each group gives.
    let mut given: BTreeMap<&str, usize> = BTreeMap::new();
    let mut group_fields: Vec<BTreeSet<&str>> = vec![BTreeSet::new(); groups];
    for (index, record) in records.iter().enumerate() {
        if let Payload::Fact { field, .. } = &record.payload {
            let at = given.entry(field.as_str()).or_insert(place[index]);
            *at = (*at).min(place[index]);
            group_fields[group[index]].insert(field.as_str());
        }
    }

    // A document's type is read from every document record, so a kept act that names a
    // document an observation sent back keeps that document's type (A20.3).
    let documents = document_types(records);
    // Each binding: where it is read, its slot, its identity and the role it gives.
    let bindings: Vec<(usize, &str, &Identity, Option<String>)> = records
        .iter()
        .enumerate()
        .filter_map(|(index, record)| match &record.payload {
            Payload::Binding {
                slot,
                identity,
                role,
                ..
            } => Some((
                place[index],
                slot.as_str(),
                identity,
                match typed_at(typed, record) {
                    Some(typed) => slot_role(typed.definition, slot),
                    None => role.clone(),
                },
            )),
            _ => None,
        })
        .collect();

    let mut elements = Vec::with_capacity(element_count);
    for &index in &order {
        if !kept(index) {
            continue;
        }
        let record = &records[index];
        let at = group[index];
        let read_to = end[at];
        let element = match &record.payload {
            Payload::Act {
                placed,
                document,
                document_type,
                ..
            } => match typed_at(typed, record) {
                Some(typed) => typed_act(operation, record, typed)?,
                None => {
                    let role = match placed {
                        Some(Placed {
                            role: Some(role), ..
                        }) => Some(role.clone()),
                        Some(Placed { by: Some(by), .. }) => one_role(
                            operation,
                            record.sequence,
                            bindings
                                .iter()
                                .filter(|binding| binding.0 <= read_to && binding.1 == by)
                                .map(|binding| binding.3.clone())
                                .collect(),
                        )?,
                        _ => None,
                    };
                    let document_type = match document {
                        Some(key) => documents.get(key.as_str()).map(|held| (*held).to_owned()),
                        None => document_type.clone(),
                    };
                    (
                        placed.as_ref().map(|placed| placed.act_type.clone()),
                        document_type,
                        role,
                    )
                }
            },
            Payload::Document {
                document_type,
                issued_by,
                ..
            } if !named.contains(record.key.as_str()) => {
                let role = match issued_by {
                    Some(issuer) => one_role(
                        operation,
                        record.sequence,
                        bindings
                            .iter()
                            .filter(|binding| {
                                binding.0 <= read_to
                                    && binding.2.kind == issuer.kind
                                    && binding.2.key == issuer.key
                            })
                            .map(|binding| binding.3.clone())
                            .collect(),
                    )?,
                    None => None,
                };
                (None, Some(document_type.clone()), role)
            }
            _ => continue,
        };
        let fields_before: BTreeSet<String> = given
            .iter()
            .filter(|(_, given_at)| **given_at < first[at])
            .map(|(name, _)| (*name).to_owned())
            .collect();
        let mut fields_after = fields_before.clone();
        fields_after.extend(group_fields[at].iter().map(|name| (*name).to_owned()));
        let document = match &record.payload {
            Payload::Act { document, .. } => document.clone(),
            _ => None,
        };
        elements.push(TraceElement {
            element,
            sequence: record.sequence,
            observed_us: record.observed_us,
            document,
            fields_before,
            fields_after,
        });
    }
    let mut sent_back: Vec<i64> = sent_back
        .into_iter()
        .map(|index| records[index].sequence)
        .collect();
    sent_back.sort_unstable();
    Ok(Read {
        elements,
        sent_back,
        reordered,
    })
}

/// What [`before`] returns: the set of earlier elements for each element, the count of row
/// merges made while closing the relation, and the same relation as one bit row per element.
pub(crate) type Before = (Vec<BTreeSet<usize>>, usize, Vec<Vec<u64>>);

/// Every element before each element, directly or not (A15.4, A20.4): `i` is before `j` when
/// `i` was observed strictly earlier, both have a document type and `j`'s needs `i`'s, and the
/// relation is closed under transitivity. `elements` is in section 9's order, so every element
/// observed earlier than another sits before it in the list.
pub(crate) fn before(
    elements: &[TraceElement],
    needs: &BTreeMap<String, BTreeSet<String>>,
) -> Result<Before, Refusal> {
    check_element_count(elements.len())?;
    let mut rows = vec![vec![0u64; elements.len().div_ceil(64)]; elements.len()];
    let mut merges = 0;
    for later in 0..elements.len() {
        let Some(needed) = elements[later]
            .element
            .1
            .as_ref()
            .and_then(|document_type| needs.get(document_type))
        else {
            continue;
        };
        let (earlier_rows, later_rows) = rows.split_at_mut(later);
        let row = &mut later_rows[0];
        for (earlier, (held, predecessor)) in elements[..later]
            .iter()
            .zip(earlier_rows.iter())
            .enumerate()
        {
            if held.observed_us < elements[later].observed_us
                && held
                    .element
                    .1
                    .as_ref()
                    .is_some_and(|document_type| needed.contains(document_type))
            {
                row[earlier / 64] |= 1u64 << (earlier % 64);
                for (word, predecessor_word) in row.iter_mut().zip(predecessor) {
                    *word |= *predecessor_word;
                }
                merges += 1;
            }
        }
    }
    let before = rows
        .iter()
        .map(|row| {
            let mut reached = BTreeSet::new();
            for (index, &held_word) in row.iter().enumerate() {
                let mut word = held_word;
                while word != 0 {
                    reached.insert(index * 64 + word.trailing_zeros() as usize);
                    word &= word - 1;
                }
            }
            reached
        })
        .collect();
    Ok((before, merges, rows))
}

/// The elements directly before each element, which `trace` returns as `directly_before`:
/// those before it with no element between. `before` is closed under transitivity, so they are
/// the elements before it less every element before one of them.
pub(crate) fn direct(rows: &[Vec<u64>]) -> Vec<Vec<usize>> {
    rows.iter()
        .map(|all| {
            let mut through = vec![0u64; all.len()];
            for (index, &held_word) in all.iter().enumerate() {
                let mut word = held_word;
                while word != 0 {
                    let earlier = index * 64 + word.trailing_zeros() as usize;
                    for (held, predecessor) in through.iter_mut().zip(&rows[earlier]) {
                        *held |= *predecessor;
                    }
                    word &= word - 1;
                }
            }
            let mut direct = Vec::new();
            for (index, (&all_word, &through_word)) in all.iter().zip(&through).enumerate() {
                let mut word = all_word & !through_word;
                while word != 0 {
                    direct.push(index * 64 + word.trailing_zeros() as usize);
                    word &= word - 1;
                }
            }
            direct
        })
        .collect()
}

/// For each element, the positions in `elements` of the elements whose acts are on the same
/// document as its act and were observed strictly earlier (A44.5). Two acts are on one document
/// when both name the same document record by `document`; acts observed at the same time are
/// unordered. This order is beside the trace's and never enters its key.
pub(crate) fn on_document_before(elements: &[TraceElement]) -> Vec<Vec<usize>> {
    // Each element is compared only with the elements on its own document, in position order,
    // so acts on distinct documents cost one pass and not a comparison per pair of elements.
    let mut on_document: HashMap<&str, Vec<usize>> = HashMap::new();
    for (index, element) in elements.iter().enumerate() {
        if let Some(document) = &element.document {
            on_document
                .entry(document.as_str())
                .or_default()
                .push(index);
        }
    }
    elements
        .iter()
        .map(|later| match &later.document {
            None => Vec::new(),
            Some(document) => on_document
                .get(document.as_str())
                .into_iter()
                .flatten()
                .copied()
                .filter(|&index| elements[index].observed_us < later.observed_us)
                .collect(),
        })
        .collect()
}

/// The pairs (earlier, later) of one operation's elements that `traces` can give as
/// `on_document_order` (A44.5): each of the two elements occurs exactly once in the operation,
/// their acts are on one document, and the earlier one's act was observed strictly before the
/// later one's.
pub(crate) fn on_document_pairs(elements: &[TraceElement]) -> BTreeSet<(Element, Element)> {
    let mut occurs: HashMap<&Element, usize> = HashMap::new();
    for held in elements {
        *occurs.entry(&held.element).or_default() += 1;
    }
    let once = |held: &TraceElement| occurs.get(&held.element) == Some(&1);
    let mut pairs = BTreeSet::new();
    for (later, earlier) in elements.iter().zip(on_document_before(elements)) {
        if !once(later) {
            continue;
        }
        for index in earlier {
            if once(&elements[index]) {
                pairs.insert((elements[index].element.clone(), later.element.clone()));
            }
        }
    }
    pairs
}

/// The pairs a trace key is taken over: each element with the sorted multiset of every element
/// before it, sorted, and the index of the element each pair is read from.
pub(crate) fn pairs(
    elements: &[TraceElement],
    before: &[BTreeSet<usize>],
) -> Vec<(Element, Vec<Element>, usize)> {
    let mut pairs: Vec<(Element, Vec<Element>, usize)> = elements
        .iter()
        .zip(before)
        .enumerate()
        .map(|(index, (element, before))| {
            let mut earlier: Vec<Element> = before
                .iter()
                .map(|&earlier| elements[earlier].element.clone())
                .collect();
            earlier.sort();
            (element.element.clone(), earlier, index)
        })
        .collect();
    pairs.sort();
    pairs
}

fn element_json(element: &Element) -> Value {
    json!([element.0, element.1, element.2])
}

/// The trace key: the digest of the canonical form of the mode and the sorted pairs (A15.4).
pub(crate) fn key(
    voided: Voided,
    pairs: &[(Element, Vec<Element>, usize)],
) -> serde_json::Result<String> {
    let value = json!({
        "voided": voided.as_str(),
        "trace": pairs
            .iter()
            .map(|(element, before, _)| {
                json!([element_json(element), before.iter().map(element_json).collect::<Vec<_>>()])
            })
            .collect::<Vec<_>>(),
    });
    Ok(digest(canonical_json(&value)?.as_bytes()))
}

/// An element with the graph keys of its act type and document type (A20.5): none for one
/// that is none.
pub(crate) fn element_view(element: &Element) -> Value {
    json!({
        "act_type": element.0,
        "document_type": element.1,
        "role": element.2,
        "act_type_key": element.0.as_deref().map(|act| definition_key("act_type", act)),
        "document_type_key": element
            .1
            .as_deref()
            .map(|document_type| format!("forms/document_type/{document_type}")),
    })
}

/// What `traces` selects by in an operation's records: a document type or an act type one of
/// them names. `goal` and `typed` select in the read of the operations (A20.6).
#[derive(Debug, Default)]
pub(crate) struct Filter {
    pub document_type: Option<String>,
    pub act_type: Option<String>,
}

/// The step types of the steps an act record names that the pinned version gives.
fn step_types_of<'a>(
    record: &'a TraceRecord,
    typed: Option<&'a TypedSteps<'a>>,
) -> impl Iterator<Item = &'a StepType> + 'a {
    record
        .payload
        .act_steps()
        .into_iter()
        .filter_map(move |step| typed.and_then(|typed| typed.step_types.get(step)))
}

/// Whether an operation's records meet the filter: a record the trace keeps gives the document
/// type and one gives the act type, read as the trace reads its element. On a typed operation an
/// act's act type and document type are those of the step types it is placed on, never its own
/// fields (A20.6); on an untyped one they are its own, its document type read through the
/// document its `document` names when it names one, from every document record. A document a
/// kept act names gives its type through that act alone, as it is no element of its own. Under
/// `voided=drop` only the records the trace keeps are matched. This reads no role, and an act
/// placed on several steps is matched by any of them, so an operation `trace` refuses is matched
/// as any other.
pub(crate) fn matches(
    filter: &Filter,
    records: &[TraceRecord],
    typed: Option<&TypedSteps<'_>>,
    voided: Voided,
) -> bool {
    let left_out = match voided {
        Voided::Keep => HashSet::new(),
        Voided::Drop => sent_back_records(records),
    };
    let kept: Vec<&TraceRecord> = records
        .iter()
        .enumerate()
        .filter(|(index, _)| !left_out.contains(index))
        .map(|(_, record)| record)
        .collect();
    let documents = document_types(records);
    let named: HashSet<&str> = kept
        .iter()
        .filter_map(|record| match &record.payload {
            Payload::Act {
                document: Some(key),
                ..
            } => Some(key.as_str()),
            _ => None,
        })
        .collect();
    let document_type = filter.document_type.as_deref().is_none_or(|wanted| {
        kept.iter().any(|record| match &record.payload {
            Payload::Document { document_type, .. } => {
                document_type == wanted && !named.contains(record.key.as_str())
            }
            Payload::Act {
                document,
                document_type,
                ..
            } => match typed_at(typed, record) {
                Some(typed) => step_types_of(record, Some(typed))
                    .any(|step| step.document_type.as_deref() == Some(wanted)),
                None => match document {
                    Some(key) => documents
                        .get(key.as_str())
                        .is_some_and(|held| *held == wanted),
                    None => document_type.as_deref() == Some(wanted),
                },
            },
            _ => false,
        })
    });
    let act_type = filter.act_type.as_deref().is_none_or(|wanted| {
        kept.iter().any(|record| match &record.payload {
            Payload::Act { placed, .. } => match typed_at(typed, record) {
                Some(typed) => step_types_of(record, Some(typed)).any(|step| step.act == wanted),
                None => placed
                    .as_ref()
                    .is_some_and(|placed| placed.act_type == wanted),
            },
            _ => false,
        })
    });
    document_type && act_type
}

#[cfg(test)]
#[path = "trace_tests.rs"]
mod tests;
