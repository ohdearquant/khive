//! forms.check: a set of forms and answers against the forms' own rules, and
//! the lines of those forms that no answer gives.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};

use khive_runtime::RuntimeError;
use khive_storage::Entity;
use khive_types::EdgeRelation;
use serde_json::{json, Value};
use uuid::Uuid;

use super::computed;
use super::params::{self, Args};
use super::premises;
use super::read::{cite, form_name, names};
use super::views::usage;
use super::{rule_origin, Ctx};
use crate::store::{
    invalid, is_general, is_stating, label, line_relation, pending_premises, prop, prop_text,
    quoted_names, scalar, strings, type_of, wordings, Graph,
};
use crate::text::normalize;
use crate::vocab::{self, FIELD_VALUE, FORM, FORM_ITEM, FORM_RULE, FORM_SECTION};

/// The keys an answer given as a list entry may carry.
const ANSWER_KEYS: [&str; 7] = ["subject", "form", "field", "row", "state", "value", "key"];

/// The printed lines an answer fills: the form and folded subject when it
/// names one, the field, and the folded state of the line. An answer that
/// names no subject fills the lines about none.
type Slot = (Option<Uuid>, Option<String>, Uuid, Option<String>);

/// A printed line of a checked form that asks for a field.
struct Line<'g> {
    item: &'g Entity,
    form: &'g Entity,
    /// The item's own field, or the choice value it prints.
    target: Uuid,
    /// The subject the line is about, as its form declares it.
    subject: Option<String>,
    slot: Slot,
    rows: u64,
    necessity: Option<String>,
    group: Option<String>,
    /// The folded ids of the subjects the line's value selects from.
    selects: Vec<String>,
}

fn number(node: &Entity, key: &str) -> f64 {
    prop(node, key).and_then(Value::as_f64).unwrap_or(f64::MAX)
}

/// An answer a date field takes: an ISO 8601 calendar date written YYYY-MM-DD that exists in
/// the proleptic Gregorian calendar, or a list of them.
fn is_date_answer(value: &Value) -> bool {
    match value {
        Value::String(text) => is_calendar_date(text),
        Value::Array(list) => {
            !list.is_empty()
                && list
                    .iter()
                    .all(|value| value.as_str().is_some_and(is_calendar_date))
        }
        _ => false,
    }
}

fn is_calendar_date(text: &str) -> bool {
    let shaped = text.len() == 10
        && text.bytes().enumerate().all(|(at, byte)| match at {
            4 | 7 => byte == b'-',
            _ => byte.is_ascii_digit(),
        });
    shaped && chrono::NaiveDate::parse_from_str(text, "%Y-%m-%d").is_ok()
}

/// The items of the checked forms that ask for a field but are bound to none
/// yet, each with its form.
type Unbound<'g> = Vec<(&'g Entity, &'g Entity)>;

/// The lines of the checked forms that ask for a field, form by form in
/// printed order, and the items that ask for one and are bound to none. A
/// line that states or computes its field is never asked, so it is neither.
fn lines_of<'g>(graph: &'g Graph, set: &[&'g Entity]) -> (Vec<Line<'g>>, Unbound<'g>) {
    let mut lines = Vec::new();
    let mut unbound = Vec::new();
    for form in set.iter().copied() {
        let subjects = graph.subjects_of(&graph.key(form.id).unwrap_or_default());
        let mut items: Vec<&Entity> = graph
            .items_in(form.id)
            .into_iter()
            .filter_map(|i| graph.get(i))
            .filter(|i| prop_text(i, "item_kind").is_some_and(|k| vocab::item_needs_field(&k)))
            .filter(|i| !is_stating(i) && line_relation(i) != computed::COMPUTES)
            .collect();
        items.sort_by(|a, b| {
            number(a, "page")
                .total_cmp(&number(b, "page"))
                .then(number(a, "order").total_cmp(&number(b, "order")))
                .then(a.id.cmp(&b.id))
        });
        for item in items {
            let Some(target) = graph.out(item.id, EdgeRelation::VariantOf).first().copied() else {
                unbound.push((form, item));
                continue;
            };
            let field = if graph.is(target, FIELD_VALUE) {
                match graph.parent_field(target) {
                    Some(field) => field,
                    None => {
                        unbound.push((form, item));
                        continue;
                    }
                }
            } else {
                target
            };
            let subject = prop_text(item, "about");
            let folded = subject.as_deref().map(normalize);
            let subject_rows = folded
                .as_ref()
                .and_then(|s| subjects.get(s))
                .and_then(|s| prop(s, "repeats"))
                .and_then(Value::as_u64);
            lines.push(Line {
                item,
                form,
                target,
                rows: prop(item, "repeats")
                    .and_then(Value::as_u64)
                    .or(subject_rows)
                    .unwrap_or(1)
                    .max(1),
                slot: (
                    folded.as_ref().map(|_| form.id),
                    folded,
                    field,
                    prop_text(item, "state").map(|s| normalize(&s)),
                ),
                subject,
                necessity: prop_text(item, "necessity"),
                group: prop_text(item, "group"),
                selects: strings(prop(item, "selects"))
                    .iter()
                    .map(|s| normalize(s))
                    .collect(),
            });
        }
    }
    (lines, unbound)
}

/// One answer as the caller gives it. A list entry is keyed by subject, row
/// and state; an entry of the object form names a field only.
struct Answer {
    subject: Option<String>,
    form: Option<String>,
    field: String,
    row: Option<u64>,
    state: Option<String>,
    value: Value,
    /// What a field that compares by key compares this answer by.
    key: Option<String>,
    keyed: bool,
}

impl Answer {
    fn view(&self) -> Value {
        json!({
            "subject": self.subject,
            "form": self.form,
            "field": self.field,
            "row": self.row,
            "state": self.state,
        })
    }
}

fn answers(args: &Args) -> Result<Vec<Answer>, RuntimeError> {
    match args.get("answers") {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Object(map)) => Ok(map
            .iter()
            .map(|(field, value)| Answer {
                subject: None,
                form: None,
                field: field.clone(),
                row: None,
                state: None,
                value: value.clone(),
                key: None,
                keyed: false,
            })
            .collect()),
        Some(Value::Array(list)) => list
            .iter()
            .map(|entry| {
                let obj = params::entry(entry, "answer")?;
                if let Some(key) = obj.keys().find(|k| !ANSWER_KEYS.contains(&k.as_str())) {
                    return Err(invalid(format!(
                        "an answer takes no key \"{key}\"; it takes {}",
                        ANSWER_KEYS.join(", ")
                    )));
                }
                let row = match obj.get("row") {
                    None | Some(Value::Null) => None,
                    Some(row) => Some(row.as_u64().filter(|r| *r >= 1).ok_or_else(|| {
                        invalid("an answer's row is a whole number, at least 1")
                    })?),
                };
                Ok(Answer {
                    subject: params::opt_text(obj, "subject")?,
                    form: params::opt_text(obj, "form")?,
                    field: params::text(obj, "field")?,
                    row,
                    state: params::opt_text(obj, "state")?,
                    value: obj.get("value").cloned().unwrap_or(Value::Null),
                    key: params::opt_text(obj, "key")?,
                    keyed: true,
                })
            })
            .collect(),
        Some(_) => Err(invalid(
            "answers is an object of field to answer, or a list of {subject?, form?, field, row?, state?, value, key?}",
        )),
    }
}

/// A line of the checked forms that states or computes `field` of the
/// subject, on the named form or on any form of the set, with that form.
fn stating_line<'g>(
    graph: &'g Graph,
    set: &[&'g Entity],
    form: Option<Uuid>,
    subject: Option<&str>,
    field: Uuid,
) -> Option<(&'g Entity, &'g Entity)> {
    let bound = |item: Uuid| {
        let target = graph.out(item, EdgeRelation::VariantOf).first().copied()?;
        if graph.is(target, FIELD_VALUE) {
            graph.parent_field(target)
        } else {
            Some(target)
        }
    };
    set.iter()
        .copied()
        .filter(|f| form.is_none_or(|id| f.id == id))
        .flat_map(|f| {
            graph
                .items_in(f.id)
                .into_iter()
                .filter_map(|i| graph.get(i))
                .map(move |item| (f, item))
        })
        .find(|(_, item)| {
            (is_stating(item) || line_relation(item) == computed::COMPUTES)
                && prop_text(item, "about").map(|a| normalize(&a)).as_deref() == subject
                && bound(item.id) == Some(field)
        })
}

/// The slot and row an answer fills and the lines that print it, or why it
/// fits none.
fn place(
    graph: &Graph,
    set: &[&Entity],
    lines: &[Line<'_>],
    answer: &Answer,
    field: &Entity,
) -> Result<(Slot, u64, Vec<usize>), String> {
    if !answer.keyed {
        let slot: Slot = (None, None, field.id, None);
        let printed: Vec<usize> = lines
            .iter()
            .enumerate()
            .filter(|(_, l)| l.slot == slot)
            .map(|(i, _)| i)
            .collect();
        // An answer that names no subject fills only lines about none. Where
        // the checked forms ask for its field only of subjects, it fills
        // nothing, holds no premise, and says so.
        let mut whose: Vec<String> = lines
            .iter()
            .filter(|l| l.slot.2 == field.id)
            .filter_map(|l| l.subject.clone())
            .collect();
        whose.sort();
        whose.dedup();
        if printed.is_empty() && !whose.is_empty() {
            return Err(format!(
                "the checked forms ask for \"{}\" only of subjects ({}); answer it as a list entry that names the subject",
                field.name,
                whose
                    .iter()
                    .map(|s| format!("\"{s}\""))
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        return Ok((slot, 1, printed));
    }
    let whose = match &answer.subject {
        Some(subject) => format!("of \"{subject}\""),
        None => "of no subject".to_owned(),
    };
    let (form, subject) = match &answer.subject {
        None => (None, None),
        Some(subject) => {
            let folded = normalize(subject);
            let mut forms: Vec<&Entity> = set
                .iter()
                .copied()
                .filter(|f| {
                    graph
                        .subjects_of(&graph.key(f.id).unwrap_or_default())
                        .contains_key(&folded)
                })
                .collect();
            if let Some(spec) = &answer.form {
                let named = graph
                    .find_form(spec)
                    .ok()
                    .filter(|f| set.iter().any(|s| s.id == f.id))
                    .ok_or_else(|| format!("form \"{spec}\" is not in the checked set"))?;
                forms.retain(|f| f.id == named.id);
            }
            match forms.as_slice() {
                [] => {
                    return Err(format!(
                        "no such subject: no checked form declares \"{subject}\""
                    ))
                }
                [one] => (Some(one.id), Some(folded)),
                many => {
                    return Err(format!(
                        "subject \"{subject}\" is declared by {}; name the form",
                        many.iter()
                            .map(|f| form_name(f))
                            .collect::<Vec<_>>()
                            .join(" and ")
                    ))
                }
            }
        }
    };
    let asking: Vec<usize> = lines
        .iter()
        .enumerate()
        .filter(|(_, l)| l.slot.0 == form && l.slot.1 == subject && l.slot.2 == field.id)
        .map(|(i, _)| i)
        .collect();
    if asking.is_empty() {
        if let Some((stating_form, line)) =
            stating_line(graph, set, form, subject.as_deref(), field.id)
        {
            if line_relation(line) == computed::COMPUTES {
                return Err(format!(
                    "the line \"{}\" of {} computes \"{}\" {whose} from other lines, and a computed line is never asked, so no answer fills it",
                    label(line),
                    form_name(stating_form),
                    field.name
                ));
            }
            return Err(format!(
                "the line \"{}\" of {} states \"{}\" {whose}, and a stating line is never asked, so no answer fills it",
                label(line),
                form_name(stating_form),
                field.name
            ));
        }
        return Err(format!(
            "no line of the checked forms asks for \"{}\" {whose}",
            field.name
        ));
    }
    let state = answer.state.as_deref().map(normalize);
    let printed: Vec<usize> = asking
        .iter()
        .copied()
        .filter(|i| lines[*i].slot.3 == state)
        .collect();
    if printed.is_empty() {
        let state_of = |s: Option<String>| {
            s.map(|s| format!("\"{s}\""))
                .unwrap_or_else(|| "no state".to_owned())
        };
        let mut states: Vec<String> = asking
            .iter()
            .map(|i| state_of(prop_text(lines[*i].item, "state")))
            .collect();
        states.sort();
        states.dedup();
        return Err(format!(
            "the lines asking for \"{}\" {whose} are in {}; the answer names {}",
            field.name,
            states.join(", "),
            state_of(answer.state.clone())
        ));
    }
    let rows = printed.iter().map(|i| lines[*i].rows).max().unwrap_or(1);
    let row = match answer.row {
        Some(row) if row > rows => {
            return Err(format!(
                "row {row}, but the line asking for \"{}\" {whose} has {rows} row(s)",
                field.name
            ))
        }
        Some(row) => row,
        None if rows > 1 => {
            return Err(format!(
                "the line asking for \"{}\" {whose} repeats {rows} times; name a row",
                field.name
            ))
        }
        None => 1,
    };
    Ok(((form, subject, field.id, state), row, printed))
}

/// What the answers give: fields and values for rule premises, and slots by
/// row for printed lines.
#[derive(Default)]
struct Given {
    fields: HashSet<Uuid>,
    values: HashSet<Uuid>,
    rows: HashSet<(Slot, u64)>,
    choices: HashSet<(Slot, u64, Uuid)>,
    /// What fills each row of a slot for comparison.
    texts: HashMap<(Slot, u64), ComparedAnswer>,
    /// The channel the call names, folded (ADR-223 A13.4).
    channel: Option<String>,
}

impl Given {
    /// Whether an answer in play for `field` is the JSON boolean `answer`, within one form's
    /// subject when the leaf names one (ADR-223 A14.2). An answer listed as unresolved is not
    /// in play, so it holds no such leaf.
    fn answered(&self, field: Uuid, scope: Option<(Uuid, &String)>, answer: bool) -> bool {
        self.texts
            .iter()
            .any(|(((owner, about, slot_field, _), _), (_, _, typed))| {
                *slot_field == field
                    && scope.is_none_or(|(form, subject)| {
                        *owner == Some(form) && about.as_ref() == Some(subject)
                    })
                    && *typed == Some(Value::Bool(answer))
            })
    }

    /// Whether any row of a line is answered: for an option, by its value.
    fn line_filled(&self, graph: &Graph, line: &Line<'_>) -> bool {
        (1..=line.rows).any(|row| {
            if graph.is(line.target, FIELD_VALUE) {
                self.choices
                    .contains(&(line.slot.clone(), row, line.target))
            } else {
                self.rows.contains(&(line.slot.clone(), row))
            }
        })
    }
}

/// An item that prints a line is answered only through its own slot: an item
/// about a subject by an answer for that subject, an item about none by an
/// answer that names none. Any other item, by any answer for its field or
/// value.
fn item_answered(
    graph: &Graph,
    item: Uuid,
    given: &Given,
    lines: &HashMap<Uuid, &Line<'_>>,
) -> bool {
    match lines.get(&item) {
        Some(line) => given.line_filled(graph, line),
        None => graph
            .out(item, EdgeRelation::VariantOf)
            .iter()
            .any(|t| given.fields.contains(t) || given.values.contains(t)),
    }
}

fn met(
    graph: &Graph,
    target: Uuid,
    given: &Given,
    lines: &HashMap<Uuid, &Line<'_>>,
    forms: &HashSet<Uuid>,
) -> bool {
    let computing = |item: Uuid| {
        graph
            .get(item)
            .is_some_and(|i| line_relation(i) == computed::COMPUTES)
    };
    match graph.get(target).map(type_of) {
        Some(FORM) => forms.contains(&target),
        // A computed line is never asked, so no rule leaves it unfilled.
        Some(FORM_ITEM) if computing(target) => true,
        Some(FORM_ITEM) => item_answered(graph, target, given, lines),
        Some(FORM_SECTION) => {
            // A section is filled when every item in it that asks for a field
            // is answered; a section of attachments alone, when any item is.
            let items = graph.items_in(target);
            let asking: Vec<Uuid> = items
                .iter()
                .copied()
                .filter(|item| {
                    graph
                        .get(*item)
                        .and_then(|i| prop_text(i, "item_kind"))
                        .is_some_and(|k| vocab::item_needs_field(&k))
                        && !computing(*item)
                })
                .collect();
            if asking.is_empty() {
                items
                    .iter()
                    .any(|item| item_answered(graph, *item, given, lines))
            } else {
                asking
                    .iter()
                    .all(|item| item_answered(graph, *item, given, lines))
            }
        }
        // A subject a rule brings into play is not a finding of its own: its
        // required lines are reported one by one as missing.
        _ => true,
    }
}

/// The items on the checked forms that ask for a field, as citations.
fn asked_on(graph: &Graph, field: Uuid, forms: &HashSet<Uuid>) -> Vec<Value> {
    graph
        .items_of_field(field)
        .into_iter()
        .filter_map(|i| graph.get(i))
        .filter(|i| graph.form_of(i).is_some_and(|f| forms.contains(&f.id)))
        .map(usage)
        .collect()
}

/// Whether the answers ask for a line: every node on its way that a printed
/// rule enables (the item, each section holding it, its subject) is enabled
/// by at least one rule whose premise holds.
fn asked(
    graph: &Graph,
    line: &Line<'_>,
    gates: &HashMap<Uuid, bool>,
    subjects: &HashMap<Uuid, HashMap<String, Uuid>>,
) -> bool {
    asked_item(
        graph,
        line.form.id,
        line.item.id,
        line.slot.1.as_ref(),
        gates,
        subjects,
    )
}

/// `asked` for an item of a form, about a folded subject or none.
fn asked_item(
    graph: &Graph,
    form: Uuid,
    item: Uuid,
    subject: Option<&String>,
    gates: &HashMap<Uuid, bool>,
    subjects: &HashMap<Uuid, HashMap<String, Uuid>>,
) -> bool {
    let mut on_the_way = vec![item];
    let mut node = item;
    while let Some(section) = graph
        .incoming(node, EdgeRelation::Contains)
        .into_iter()
        .find(|p| graph.is(*p, FORM_SECTION) && !on_the_way.contains(p))
    {
        on_the_way.push(section);
        node = section;
    }
    if let Some(subject) = subject.and_then(|s| subjects.get(&form)?.get(s)) {
        on_the_way.push(*subject);
    }
    on_the_way
        .iter()
        .all(|node| gates.get(node).copied().unwrap_or(true))
}

/// What a missing finding names: one row of a line (none when it does not
/// repeat), any row of a repeating line, or any line of a group.
enum Need {
    Row(Option<u64>),
    AnyRow,
    Group,
}

fn missing(graph: &Graph, lines: &[Line<'_>], members: &[usize], need: Need) -> Value {
    let first = &lines[members[0]];
    let necessity = match &need {
        Need::Row(_) => "required",
        Need::AnyRow => "at_least_one_row",
        Need::Group => "one_of",
    };
    let printed: Vec<Value> = members
        .iter()
        .map(|i| {
            let item = lines[*i].item;
            json!({
                "id": item.id.to_string(),
                "label": label(item),
                "page": prop(item, "page"),
                "order": prop(item, "order"),
            })
        })
        .collect();
    let labels = members
        .iter()
        .map(|i| format!("\"{}\"", label(lines[*i].item)))
        .collect::<Vec<_>>()
        .join(", ");
    let form = form_name(first.form);
    let row = match need {
        Need::Group => {
            let group = first.group.clone().unwrap_or_default();
            return json!({
                "kind": "missing",
                "form": cite(first.form),
                "necessity": necessity,
                "group": group,
                "lines": printed,
                "message": format!("{form} asks for one line of the group \"{group}\" ({labels}); no answer gives any of them"),
            });
        }
        Need::Row(row) => row,
        Need::AnyRow => None,
    };
    let field = graph
        .get(first.slot.2)
        .map(|f| f.name.clone())
        .unwrap_or_default();
    let state = prop_text(first.item, "state");
    let what = match (&need, row) {
        (Need::AnyRow, _) => "at least one row of ".to_owned(),
        (_, Some(row)) => format!("row {row} of "),
        _ => String::new(),
    };
    let whose = first
        .subject
        .as_ref()
        .map(|s| format!(" of \"{s}\""))
        .unwrap_or_default();
    let in_state = state
        .as_ref()
        .map(|s| format!(" ({s})"))
        .unwrap_or_default();
    json!({
        "kind": "missing",
        "form": cite(first.form),
        "necessity": necessity,
        "subject": first.subject,
        "field": field,
        "state": state,
        "row": row,
        "filled_by": prop_text(first.item, "filled_by"),
        "known_to": prop_text(first.item, "known_to"),
        "lines": printed,
        "message": format!("{form} asks for {what}\"{field}\"{whose}{in_state} on {labels}; no answer gives it"),
    })
}

/// An answer that fits a line: how it shows itself, its field, the slot and
/// row it fills, the lines that print that slot, the values it chooses when
/// its field is a choice, and its texts and key for constraints.
struct Placed {
    view: Value,
    field: Uuid,
    slot: Slot,
    row: u64,
    printed: Vec<usize>,
    values: Vec<Uuid>,
    texts: Vec<String>,
    key: Option<String>,
    typed: Option<Value>,
}

type ComparedAnswer = (Vec<String>, Option<String>, Option<Value>);

/// What the answers in play give.
fn given_of(placed: &[Placed], in_play: &[bool]) -> Given {
    let mut given = Given::default();
    for (answer, _) in placed.iter().zip(in_play).filter(|(_, on)| **on) {
        given.fields.insert(answer.field);
        given.rows.insert((answer.slot.clone(), answer.row));
        given
            .texts
            .entry((answer.slot.clone(), answer.row))
            .or_insert_with(|| {
                (
                    answer.texts.clone(),
                    answer.key.clone(),
                    answer.typed.clone(),
                )
            });
        for value in &answer.values {
            given.values.insert(*value);
            given
                .choices
                .insert((answer.slot.clone(), answer.row, *value));
        }
    }
    given
}

/// Whether every premise of a rule is given: a value by an answer choosing
/// it, a field by any answer for it.
fn premises_hold(graph: &Graph, rule: &Entity, given: &Given) -> bool {
    match premises::of(rule) {
        Ok(Some(groups)) => {
            if groups.iter().flatten().any(|leaf| leaf.pending.is_some()) {
                return false;
            }
            // With no channel named, a rule with a channel leaf holds for nothing,
            // whatever its other groups hold (ADR-223 A13.5).
            if given.channel.is_none() && groups.iter().flatten().any(|leaf| leaf.channel.is_some())
            {
                return false;
            }
            let form = graph.form_of(rule).map(|form| form.id);
            return groups.iter().any(|group| {
                group.iter().all(|leaf| {
                    if let Some(channel) = &leaf.channel {
                        return given.channel.as_deref() == Some(normalize(channel).as_str());
                    }
                    let Some(target) = leaf.target.as_deref().and_then(|s| Uuid::parse_str(s).ok())
                    else {
                        return false;
                    };
                    match &leaf.subject {
                        None => match leaf.answer {
                            Some(answer) => given.answered(target, None, answer),
                            None => {
                                given.fields.contains(&target) || given.values.contains(&target)
                            }
                        },
                        Some(subject) => {
                            let Some(form) = form else {
                                return false;
                            };
                            if let Some(answer) = leaf.answer {
                                given.answered(target, Some((form, subject)), answer)
                            } else if graph.is(target, FIELD_VALUE) {
                                given
                                    .choices
                                    .iter()
                                    .any(|((owner, about, _, _), _, value)| {
                                        *owner == Some(form)
                                            && about.as_ref() == Some(subject)
                                            && *value == target
                                    })
                            } else {
                                given.rows.iter().any(|((owner, about, field, _), _)| {
                                    *owner == Some(form)
                                        && about.as_ref() == Some(subject)
                                        && *field == target
                                })
                            }
                        }
                    }
                })
            });
        }
        Err(_) => return false,
        Ok(None) => {}
    }
    graph.out(rule.id, EdgeRelation::DependsOn).iter().all(|p| {
        if graph.is(*p, FIELD_VALUE) {
            given.values.contains(p)
        } else {
            given.fields.contains(p)
        }
    })
}

/// Each node a rule of the checked forms enables, and whether a rule that
/// enables it holds. A rule with a premise still undecided holds for nothing,
/// so what it enables is not asked meanwhile.
fn rule_gates(graph: &Graph, forms: &HashSet<Uuid>, given: &Given) -> HashMap<Uuid, bool> {
    let mut gates: HashMap<Uuid, bool> = HashMap::new();
    for rule in graph.of_type(FORM_RULE) {
        if rule_origin::learned(rule) || !graph.form_of(rule).is_some_and(|f| forms.contains(&f.id))
        {
            continue;
        }
        let holds = pending_premises(rule).is_empty() && premises_hold(graph, rule, given);
        for target in graph.out(rule.id, EdgeRelation::Enables) {
            *gates.entry(target).or_insert(false) |= holds;
        }
    }
    gates
}

/// A line a form prints and asks of someone that is bound to no field yet,
/// so no answer can fill it.
fn unbound_line(form: &Entity, item: &Entity) -> Value {
    let pending = prop_text(item, "field_pending");
    let next = match &pending {
        Some(wording) => format!("\"{wording}\" waits for forms.same or forms.split"),
        None => "bind it to a field with forms.same".to_owned(),
    };
    json!({
        "kind": "line_without_field",
        "form": cite(form),
        "subject": prop_text(item, "about"),
        "line": {
            "id": item.id.to_string(),
            "label": label(item),
            "page": prop(item, "page"),
            "order": prop(item, "order"),
        },
        "field_pending": pending,
        "message": format!(
            "{} prints \"{}\", which asks for no field yet, so no answer can fill it; {next}",
            form_name(form),
            label(item)
        ),
    })
}

/// An answer as a constraint compares it under its field's comparison, or
/// none when the field compares by key and the answer gives no key, or by
/// digits and the answer holds no digit. List items compare as text where
/// they are text, and otherwise compare structurally.
#[derive(PartialEq)]
enum ComparisonValue {
    Text(String),
    Typed(Value),
    Key(ComparisonType, String),
}

#[derive(PartialEq)]
enum ComparisonType {
    Text,
    Boolean,
    List,
}

fn compared_value(comparison: &str, given: &ComparedAnswer) -> Option<ComparisonValue> {
    let (texts, key, typed) = given;
    if comparison == "key" {
        let kind = match typed {
            Some(Value::Bool(_)) => ComparisonType::Boolean,
            Some(Value::Array(_)) => ComparisonType::List,
            _ => ComparisonType::Text,
        };
        return key.clone().map(|key| ComparisonValue::Key(kind, key));
    }
    let normalize_text = |t: &str| match comparison {
        "folded" => t
            .split_whitespace()
            .map(str::to_lowercase)
            .collect::<Vec<_>>()
            .join(" "),
        "digits" => t.chars().filter(|c| c.is_ascii_digit()).collect(),
        _ => t.trim().to_owned(),
    };
    if let Some(value) = typed {
        if comparison == "digits"
            && !texts
                .iter()
                .any(|text| text.chars().any(|c| c.is_ascii_digit()))
        {
            return None;
        }
        let value = match value {
            Value::Array(items) => Value::Array(
                items
                    .iter()
                    .map(|item| match item {
                        Value::String(text) => Value::String(normalize_text(text)),
                        _ => item.clone(),
                    })
                    .collect(),
            ),
            _ => value.clone(),
        };
        return Some(ComparisonValue::Typed(value));
    }
    let text = texts
        .iter()
        .map(|text| normalize_text(text))
        .collect::<Vec<_>>()
        .join("\u{1f}");
    (comparison != "digits" || text.chars().any(|c| c.is_ascii_digit()))
        .then_some(ComparisonValue::Text(text))
}

/// The lines of a checked form that one end of a constraint names: its
/// subject, its state, and a field answering to the end's wording.
fn end_lines(graph: &Graph, lines: &[Line<'_>], form: Uuid, end: &Value) -> Vec<usize> {
    let text = |key: &str| end.get(key).and_then(Value::as_str).map(normalize);
    let (subject, state) = (text("subject"), text("state"));
    let field = text("field").unwrap_or_default();
    lines
        .iter()
        .enumerate()
        .filter(|(_, l)| {
            l.form.id == form
                && l.slot.1 == subject
                && l.slot.3 == state
                && graph.get(l.slot.2).is_some_and(|f| {
                    wordings(f).contains(&field)
                        || strings(prop(f, "former_names"))
                            .iter()
                            .any(|n| normalize(n) == field)
                })
        })
        .map(|(i, _)| i)
        .collect()
}

/// A line of a checked form that computes its field (ADR-223 Amendment 12).
struct Computing<'g> {
    item: &'g Entity,
    form: &'g Entity,
    /// The folded subject the line is about.
    subject: Option<String>,
    field: Option<Uuid>,
    sources: Vec<computed::Source>,
}

/// A source within one checked form, ignoring the answer's row and state.
type SourceKey = (Uuid, String, Uuid);

/// Collect stated sources in the same walk as computing lines. Refuse unreadable
/// computations before reporting any findings.
fn computing_of<'g>(
    graph: &'g Graph,
    set: &[&'g Entity],
) -> Result<(Vec<Computing<'g>>, HashSet<SourceKey>), RuntimeError> {
    let mut lines = Vec::new();
    let mut stated = HashSet::new();
    for form in set.iter().copied() {
        for item in graph
            .items_in(form.id)
            .into_iter()
            .filter_map(|i| graph.get(i))
        {
            let relation = line_relation(item);
            if relation != computed::COMPUTES && relation != "states" {
                continue;
            }
            let subject = prop_text(item, "about").map(|s| normalize(&s));
            let field = computed::bound_field(graph, item);
            if relation == computed::COMPUTES {
                lines.push(Computing {
                    item,
                    form,
                    subject,
                    field,
                    sources: computed::computing_sources(graph, item)?,
                });
            } else if let (Some(subject), Some(field)) = (subject, field) {
                stated.insert((form.id, subject, field));
            }
        }
    }
    Ok((lines, stated))
}

/// The premises of a rule that a computing line of the rule's form carries, as
/// `{subject, field}` with the field's name. A premise that names no subject, and each premise of
/// a rule without groups, reads its field of any subject, so it waits on every computing line of
/// the form on that field.
fn computed_premises(
    graph: &Graph,
    rule: &Entity,
    form: Uuid,
    computing: &[Computing<'_>],
) -> Vec<Value> {
    let leaves: Vec<(Option<String>, Uuid)> = match premises::of(rule) {
        Ok(Some(groups)) => groups
            .iter()
            .flatten()
            .filter_map(|leaf| {
                let target = Uuid::parse_str(leaf.target.as_deref()?).ok()?;
                Some((leaf.subject.as_deref().map(normalize), target))
            })
            .collect(),
        Ok(None) => graph
            .out(rule.id, EdgeRelation::DependsOn)
            .into_iter()
            .map(|target| (None, target))
            .collect(),
        // Not reached from `check`: before any finding it runs `premises::of` on every rule of
        // every form in the set and refuses the call on the first rule whose premises do not
        // parse, and its rule loop walks the same rules.
        Err(_) => Vec::new(),
    };
    let mut out: Vec<Value> = Vec::new();
    for (subject, target) in leaves {
        let field = if graph.is(target, FIELD_VALUE) {
            graph.parent_field(target)
        } else {
            Some(target)
        };
        for line in computing.iter().filter(|c| {
            c.form.id == form
                && c.field.is_some()
                && c.field == field
                && (subject.is_none() || c.subject == subject)
        }) {
            let entry = json!({
                "subject": prop_text(line.item, "about"),
                "field": field.and_then(|f| graph.get(f)).map(|f| f.name.clone()),
            });
            if !out.contains(&entry) {
                out.push(entry);
            }
        }
    }
    out
}

/// Whether one end of a constraint names a computing line of the form.
fn end_computed(graph: &Graph, computing: &[Computing<'_>], form: Uuid, end: &Value) -> bool {
    let text = |key: &str| end.get(key).and_then(Value::as_str).map(normalize);
    let (subject, state) = (text("subject"), text("state"));
    let field = text("field").unwrap_or_default();
    computing.iter().any(|c| {
        c.form.id == form
            && c.subject == subject
            && prop_text(c.item, "state").map(|s| normalize(&s)) == state
            && c.field.and_then(|f| graph.get(f)).is_some_and(|f| {
                wordings(f).contains(&field)
                    || strings(prop(f, "former_names"))
                        .iter()
                        .any(|n| normalize(n) == field)
            })
    })
}

/// Each computing line in force, with the sources not available in this
/// call (ADR-223 A12.4). An asking source is available when an answer in play
/// gives it, a stating source always is, and a computing source is available
/// when it is in force and its own sources all are. No value is computed.
fn computed_lines(
    graph: &Graph,
    mut available: HashSet<SourceKey>,
    computing: &[Computing<'_>],
    given: &Given,
    gates: &HashMap<Uuid, bool>,
    subjects: &HashMap<Uuid, HashMap<String, Uuid>>,
) -> Vec<Value> {
    if computing.is_empty() {
        return Vec::new();
    }
    let in_force: Vec<bool> = computing
        .iter()
        .map(|c| {
            asked_item(
                graph,
                c.form.id,
                c.item.id,
                c.subject.as_ref(),
                gates,
                subjects,
            )
        })
        .collect();
    // A computing line takes precedence even when gated off. Preserve the first
    // carrier if a damaged revision contains more than one.
    let mut carriers = HashMap::new();
    for (i, line) in computing.iter().enumerate() {
        if let (Some(subject), Some(field)) = (&line.subject, line.field) {
            carriers
                .entry((line.form.id, subject.clone(), field))
                .or_insert(i);
        }
    }
    for ((form, subject, field, _), _) in &given.rows {
        if let (Some(form), Some(subject)) = (form, subject) {
            available.insert((*form, subject.clone(), *field));
        }
    }
    let key = |form, source: &computed::Source| (form, normalize(&source.subject), source.field);
    let mut waiting = vec![0usize; computing.len()];
    let mut dependents = vec![Vec::new(); computing.len()];
    let mut ready = VecDeque::new();
    for (i, line) in computing.iter().enumerate() {
        if !in_force[i] {
            continue;
        }
        for source in &line.sources {
            let k = key(line.form.id, source);
            if let Some(&j) = carriers.get(&k) {
                dependents[j].push(i);
            } else if available.contains(&k) {
                continue;
            }
            waiting[i] += 1;
        }
        if waiting[i] == 0 {
            ready.push_back(i);
        }
    }
    // Each completed carrier releases each dependent edge once. Missing inputs,
    // disabled carriers and cycles leave their dependents waiting.
    while let Some(j) = ready.pop_front() {
        for &i in &dependents[j] {
            waiting[i] -= 1;
            if waiting[i] == 0 {
                ready.push_back(i);
            }
        }
    }
    computing
        .iter()
        .zip(&in_force)
        .filter(|(_, on)| **on)
        .map(|(line, _)| {
            let missing: Vec<Value> = line
                .sources
                .iter()
                .filter(|s| {
                    let k = key(line.form.id, s);
                    match carriers.get(&k) {
                        Some(&j) => !in_force[j] || waiting[j] != 0,
                        None => !available.contains(&k),
                    }
                })
                .map(|s| json!({"subject": s.subject, "field": s.field_name}))
                .collect();
            json!({
                "item": line.item.id.to_string(),
                "form": cite(line.form),
                "label": label(line.item),
                "about": prop_text(line.item, "about"),
                "field": line.field.and_then(|f| graph.get(f)).map(|f| f.name.clone()),
                "computed_from": computed::view(graph, line.item).unwrap_or_else(|| json!([])),
                "evaluated": false,
                "missing_sources": missing,
            })
        })
        .collect()
}

/// forms.check: a set of forms and answers against the forms' own rules.
pub(crate) async fn check(ctx: &Ctx<'_>, params: Value) -> Result<Value, RuntimeError> {
    let args = params::args(params)?;
    let specs = params::string_list(&args, "forms")?;
    if specs.is_empty() {
        return Err(invalid("forms must name at least one form"));
    }
    let answers = answers(&args)?;
    let graph = Graph::load(ctx.runtime, ctx.token).await?;
    // The channel is the caller's statement, as every answer is (ADR-223 A13.4).
    let channel = match args.get("channel") {
        None | Some(Value::Null) => None,
        Some(Value::String(name)) if !name.trim().is_empty() => {
            let terms = graph.terms("channel");
            let term = terms.get(&normalize(name)).ok_or_else(|| {
                invalid(format!(
                    "channel \"{name}\" is not a loaded channel; load it under terms.channels"
                ))
            })?;
            Some(term.name.clone())
        }
        Some(_) => {
            return Err(invalid(
                "channel must be null or a non-empty string naming a loaded channel",
            ))
        }
    };
    let mut set: Vec<&Entity> = Vec::new();
    for spec in &specs {
        let form = graph.find_form(spec)?;
        if !set.iter().any(|f| f.id == form.id) {
            set.push(form);
        }
    }
    let in_set: HashSet<Uuid> = set.iter().map(|f| f.id).collect();
    for rule in graph.of_type(FORM_RULE) {
        if !graph.form_of(rule).is_some_and(|f| in_set.contains(&f.id)) {
            continue;
        }
        if let Some(groups) = premises::of(rule)? {
            premises::view(&graph, &groups)?;
        }
    }
    let mut findings = Vec::new();

    for (i, first) in set.iter().enumerate() {
        for second in &set[i + 1..] {
            if graph
                .either(first.id, EdgeRelation::CompetesWith)
                .contains(&second.id)
            {
                findings.push(json!({
                    "kind": "competing_forms",
                    "forms": [cite(first), cite(second)],
                    "message": format!(
                        "{} and {} are filed one or the other, never both",
                        form_name(first),
                        form_name(second)
                    ),
                }));
            }
        }
    }
    for form in &set {
        for required in graph.out(form.id, EdgeRelation::DependsOn) {
            if in_set.contains(&required) {
                continue;
            }
            let Some(required) = graph.get(required).filter(|r| type_of(r) == FORM) else {
                continue;
            };
            findings.push(json!({
                "kind": "missing_prerequisite",
                "form": cite(form),
                "requires": cite(required),
                "message": format!(
                    "{} must be filed with {}, which is not in the set",
                    form_name(form),
                    form_name(required)
                ),
            }));
        }
    }

    let (mut lines, unbound) = lines_of(&graph, &set);
    let (computing, stated) = computing_of(&graph, &set)?;
    // The subjects each checked form declares, by folded id.
    let subjects: HashMap<Uuid, HashMap<String, Uuid>> = set
        .iter()
        .map(|f| {
            let declared = graph
                .subjects_of(&graph.key(f.id).unwrap_or_default())
                .into_iter()
                .map(|(id, subject)| (id, subject.id))
                .collect();
            (f.id, declared)
        })
        .collect();
    // Each answer that fits a line, before the rules decide which lines are
    // asked.
    let mut placed: Vec<Placed> = Vec::new();
    let mut unresolved = Vec::new();
    let mut unplaced = Vec::new();
    for answer in &answers {
        let key = &answer.field;
        let field = match graph.find_field(key) {
            Ok(field) if is_general(field) => {
                let children: Vec<&Entity> = graph
                    .children_of_field(field.id)
                    .into_iter()
                    .filter_map(|c| graph.get(c))
                    .collect();
                unresolved.push(json!({
                    "answer": key,
                    "reason": format!("\"{key}\" may mean {}; answer one of them", quoted_names(&children)),
                }));
                continue;
            }
            Ok(field) => field,
            Err(error) => {
                unresolved.push(json!({"answer": key, "reason": error.to_string()}));
                continue;
            }
        };
        let value_type = prop_text(field, "value_type");
        // A boolean field takes a JSON boolean, a list field a JSON array and a date field a
        // calendar date written YYYY-MM-DD. Anything else is not an answer, so it cannot count
        // the line as filled.
        let mistyped = match value_type.as_deref() {
            Some("boolean") => {
                (!answer.value.is_boolean()).then_some("a boolean field takes true or false")
            }
            Some("list") => {
                (!answer.value.is_array()).then_some("a list field takes a list of values")
            }
            Some("date") => (!is_date_answer(&answer.value))
                .then_some("a date field takes a date written YYYY-MM-DD"),
            _ => None,
        };
        if let Some(reason) = mistyped {
            unresolved.push(json!({"answer": key, "reason": reason}));
            continue;
        }
        let texts: Vec<String> = match (&answer.value, value_type.as_deref()) {
            (Value::Bool(value), Some("boolean")) => vec![value.to_string()],
            (Value::Array(list), Some("list")) => list
                .iter()
                .map(|value| scalar(value).unwrap_or_else(|| value.to_string()))
                .collect(),
            (Value::Array(list), _) => list.iter().filter_map(scalar).collect(),
            (other, _) => scalar(other).into_iter().collect(),
        };
        let typed = match (&answer.value, value_type.as_deref()) {
            (Value::Bool(_), Some("boolean")) | (Value::Array(_), Some("list")) => {
                Some(answer.value.clone())
            }
            _ => None,
        };
        if texts.is_empty() && typed.is_none() {
            let reason = if matches!(value_type.as_deref(), Some("boolean" | "list")) {
                "an answer is text, a number, a boolean for a boolean field, or a list of values"
            } else {
                "an answer is text, a number or a list of them"
            };
            unresolved.push(json!({"answer": key, "reason": reason}));
            continue;
        }
        let (slot, row, printed) = match place(&graph, &set, &lines, answer, field) {
            Ok(placed) => placed,
            Err(reason) => {
                let mut view = answer.view();
                view["reason"] = json!(reason);
                unplaced.push(view);
                continue;
            }
        };
        // A line whose value names another subject of its form takes only the
        // subjects it lists.
        if let Some(line) = printed
            .iter()
            .map(|i| &lines[*i])
            .find(|l| !l.selects.is_empty())
        {
            let selected = match (&answer.value, value_type.as_deref()) {
                (Value::Array(list), Some("list")) => {
                    list.iter().filter_map(scalar).collect::<Vec<_>>()
                }
                _ => texts.clone(),
            };
            let outside: Vec<&String> = selected
                .iter()
                .filter(|t| !line.selects.contains(&normalize(t)))
                .collect();
            if !outside.is_empty() {
                let allowed = strings(prop(line.item, "selects"));
                findings.push(json!({
                    "kind": "subject_outside_selection",
                    "answer": outside,
                    "allowed": allowed,
                    "asked_on": [usage(line.item)],
                    "message": format!(
                        "{} is not a subject the line \"{}\" selects from ({})",
                        outside.iter().map(|t| format!("\"{t}\"")).collect::<Vec<_>>().join(", "),
                        label(line.item),
                        allowed.iter().map(|s| format!("\"{s}\"")).collect::<Vec<_>>().join(", ")
                    ),
                }));
                continue;
            }
        }
        // A choice field is answered only through a value it lists: an answer
        // outside its values is reported below and holds no premise or line.
        let mut entry = Placed {
            view: answer.view(),
            field: field.id,
            slot,
            row,
            printed,
            values: Vec::new(),
            texts: texts.clone(),
            key: answer.key.clone(),
            typed,
        };
        if value_type.as_deref() != Some("choice") {
            placed.push(entry);
            continue;
        }
        let values = graph.values_of_field(field.id);
        for text in &texts {
            let hit = values.iter().copied().find(|v| {
                graph
                    .get(*v)
                    .is_some_and(|e| normalize(&e.name) == normalize(text))
            });
            match hit {
                Some(value) => entry.values.push(value),
                None => findings.push(json!({
                    "kind": "value_outside_domain",
                    "field": field.name,
                    "answer": text,
                    "allowed": names(&graph, &values),
                    "asked_on": asked_on(&graph, field.id, &in_set),
                    "message": format!("\"{text}\" is not one of the values of \"{}\"", field.name),
                })),
            }
        }
        if !entry.values.is_empty() {
            placed.push(entry);
        }
    }

    // Rules decide which lines are asked, and an answer counts, as a premise
    // and as a filled line, only while a line it fills is asked. Leaving an
    // answer out can only turn rules off, so each pass keeps fewer answers
    // and the loop ends within one pass per answer.
    let mut in_play = vec![true; placed.len()];
    let given = loop {
        let mut given = given_of(&placed, &in_play);
        given.channel = channel.as_deref().map(normalize);
        let gates = rule_gates(&graph, &in_set, &given);
        let next: Vec<bool> = placed
            .iter()
            .map(|answer| {
                answer.printed.is_empty()
                    || answer
                        .printed
                        .iter()
                        .any(|i| asked(&graph, &lines[*i], &gates, &subjects))
            })
            .collect();
        if next == in_play {
            break given;
        }
        in_play = next;
    };
    let answers_not_asked: Vec<Value> = placed
        .iter()
        .zip(&in_play)
        .filter(|(_, on)| !**on)
        .map(|(answer, _)| {
            let mut view = answer.view.clone();
            view["reason"] =
                json!("the lines it fills are not asked: no rule that brings them into play holds");
            view
        })
        .collect();
    // Each choice in play: the slot and row it fills, its field and its value.
    let chosen: Vec<(Slot, u64, Uuid, Uuid)> = placed
        .iter()
        .zip(&in_play)
        .filter(|(_, on)| **on)
        .flat_map(|(answer, _)| {
            answer
                .values
                .iter()
                .map(move |value| (answer.slot.clone(), answer.row, answer.field, *value))
        })
        .collect();
    for (i, (first_slot, first_row, first_field, first)) in chosen.iter().enumerate() {
        for (second_slot, second_row, second_field, second) in &chosen[i + 1..] {
            // Values exclude each other within one subject, row and state.
            if (first_slot.0, &first_slot.1, &first_slot.3, first_row)
                != (second_slot.0, &second_slot.1, &second_slot.3, second_row)
            {
                continue;
            }
            if !graph
                .either(*first, EdgeRelation::CompetesWith)
                .contains(second)
            {
                continue;
            }
            let first_name = graph
                .get(*first)
                .map(|e| e.name.clone())
                .unwrap_or_default();
            let second_name = graph
                .get(*second)
                .map(|e| e.name.clone())
                .unwrap_or_default();
            let mut cited = asked_on(&graph, *first_field, &in_set);
            if second_field != first_field {
                cited.extend(asked_on(&graph, *second_field, &in_set));
            }
            findings.push(json!({
                "kind": "exclusive_values",
                "values": [first_name, second_name],
                "asked_on": cited,
                "message": format!("\"{first_name}\" and \"{second_name}\" exclude each other"),
            }));
        }
    }

    // Each node a rule of the set enables, and whether a rule enabling it holds.
    let gates = rule_gates(&graph, &in_set, &given);
    let rank = |necessity: &str| match necessity {
        "required" => 5,
        "at_least_one_row" => 4,
        "one_of" => 3,
        "not_stated" => 2,
        "optional" => 1,
        _ => 0,
    };
    let mut necessities: HashMap<Uuid, String> = HashMap::new();
    for rule in graph.of_type(FORM_RULE) {
        if rule_origin::learned(rule)
            || !graph.form_of(rule).is_some_and(|f| in_set.contains(&f.id))
            || !pending_premises(rule).is_empty()
            || !premises_hold(&graph, rule, &given)
        {
            continue;
        }
        let Some(necessity) = prop_text(rule, "necessity") else {
            continue;
        };
        for target in graph.out(rule.id, EdgeRelation::Enables) {
            if !graph.is(target, FORM_ITEM) {
                continue;
            }
            let held = necessities
                .entry(target)
                .or_insert_with(|| necessity.clone());
            if rank(&necessity) > rank(held) {
                *held = necessity.clone();
            }
        }
    }
    for line in &mut lines {
        if let Some(necessity) = necessities.get(&line.item.id) {
            line.necessity = Some(necessity.clone());
        }
    }
    let mut unchecked = Vec::new();
    let by_item: HashMap<Uuid, &Line<'_>> = lines.iter().map(|l| (l.item.id, l)).collect();
    let mut learned_rules = Vec::new();
    for rule in graph.of_type(FORM_RULE) {
        let Some(form) = graph.form_of(rule) else {
            continue;
        };
        if !in_set.contains(&form.id) {
            continue;
        }
        if rule_origin::learned(rule) {
            learned_rules.push(json!({
                "id": rule.id.to_string(), "form": cite(form),
                "text": prop_text(rule, "text").unwrap_or_else(|| rule.name.clone()),
                "origin": "learned", "evidence": prop(rule, "evidence"), "checked": false,
            }));
            continue;
        }
        let conclusions = graph.out(rule.id, EdgeRelation::Enables);
        let pending = pending_premises(rule);
        // The channels a rule's leaves name; with none named by the call, the
        // rule is neither met nor failed (ADR-223 A13.5).
        let rule_channels = premises::of(rule)?
            .map(|groups| premises::channels(&groups))
            .unwrap_or_default();
        let waits_on_channel = channel.is_none() && !rule_channels.is_empty();
        let mut waiting: Vec<String> = Vec::new();
        for (wording, _) in pending {
            if !waiting.contains(&wording) {
                waiting.push(wording);
            }
        }
        // A premise on a computed (subject, field) waits on a value no call
        // gives, so the rule is listed rather than evaluated as false. No
        // answer, decided wording or channel makes it evaluable, so it is
        // tested before the other reasons (ADR-223 A13.5); any wording it also
        // waits on stays in pending.
        let computed_on = computed_premises(&graph, rule, form.id, &computing);
        if !computed_on.is_empty() {
            let text = prop_text(rule, "text").unwrap_or_else(|| rule.name.clone());
            let mut detail = json!({
                "rule": text,
                "form": cite(form),
                "page": prop(rule, "source_page"),
                "pending": waiting,
                "reason": "computed_premise",
                "computed": computed_on,
                "message": format!(
                    "{} states \"{text}\"; it waits on a computed line, and no call evaluates a computed line",
                    form_name(form)
                ),
            });
            if let Some(groups) = premises::of(rule)? {
                detail["when"] = premises::view(&graph, &groups)?;
                if !waiting.is_empty() {
                    detail["pending_groups"] = json!(premises::pending_details(&groups));
                }
            }
            if waits_on_channel {
                detail["channels"] = json!(rule_channels);
            }
            unchecked.push(detail);
            continue;
        }
        if !waiting.is_empty() {
            // Its bound premises are only part of the printed rule, so it is
            // not evaluated until every premise names a field, and what it
            // enables is not asked meanwhile.
            let text = prop_text(rule, "text").unwrap_or_else(|| rule.name.clone());
            let mut detail = json!({
                "rule": text,
                "form": cite(form),
                "page": prop(rule, "source_page"),
                "pending": waiting,
                "message": format!(
                    "{} states \"{text}\"; it is not checked until {} is decided with forms.same or forms.split",
                    form_name(form),
                    waiting.iter().map(|w| format!("\"{w}\"")).collect::<Vec<_>>().join(", ")
                ),
            });
            if let Some(groups) = premises::of(rule)? {
                detail["when"] = premises::view(&graph, &groups)?;
                detail["pending_groups"] = json!(premises::pending_details(&groups));
            }
            if waits_on_channel {
                detail["reason"] = json!("channel_not_given");
                detail["channels"] = json!(rule_channels);
            }
            unchecked.push(detail);
            continue;
        }
        if waits_on_channel {
            let text = prop_text(rule, "text").unwrap_or_else(|| rule.name.clone());
            let mut detail = json!({
                "rule": text,
                "form": cite(form),
                "page": prop(rule, "source_page"),
                "pending": [],
                "reason": "channel_not_given",
                "channels": rule_channels,
                "message": format!(
                    "{} states \"{text}\"; it names a submission channel, and this call names none",
                    form_name(form)
                ),
            });
            if let Some(groups) = premises::of(rule)? {
                detail["when"] = premises::view(&graph, &groups)?;
            }
            unchecked.push(detail);
            continue;
        }
        // A rule whose premises are channel leaves alone has no premise edge.
        let premises = graph.out(rule.id, EdgeRelation::DependsOn);
        if (premises.is_empty() && rule_channels.is_empty()) || !premises_hold(&graph, rule, &given)
        {
            continue;
        }
        let unmet: Vec<&Entity> = conclusions
            .into_iter()
            .filter(|c| !necessities.contains_key(c))
            .filter(|c| !met(&graph, *c, &given, &by_item, &in_set))
            .filter_map(|c| graph.get(c))
            .collect();
        if unmet.is_empty() {
            continue;
        }
        let text = prop_text(rule, "text").unwrap_or_else(|| rule.name.clone());
        let page = prop(rule, "source_page")
            .and_then(scalar)
            .unwrap_or_default();
        let mut detail = json!({
            "kind": "rule_unmet",
            "rule": text,
            "form": cite(form),
            "page": prop(rule, "source_page"),
            "unmet": unmet.iter().map(|c| json!({"id": c.id.to_string(), "type": type_of(c), "name": label(c)})).collect::<Vec<_>>(),
            "message": format!(
                "{} page {page} states \"{text}\"; it applies, and {} is not filled",
                form_name(form),
                unmet.iter().map(|c| format!("\"{}\"", label(c))).collect::<Vec<_>>().join(", ")
            ),
        });
        if let Some(groups) = premises::of(rule)? {
            detail["when"] = premises::view(&graph, &groups)?;
        }
        findings.push(detail);
    }

    // The lines a necessity makes open, grouped by the slot one answer fills.
    let mut not_asked = 0usize;
    let mut slots: Vec<(Slot, Vec<usize>)> = Vec::new();
    for (i, line) in lines.iter().enumerate() {
        if !matches!(
            line.necessity.as_deref(),
            Some("required" | "one_of" | "at_least_one_row")
        ) {
            continue;
        }
        if !asked(&graph, line, &gates, &subjects) {
            not_asked += 1;
            continue;
        }
        match slots.iter_mut().find(|(slot, _)| *slot == line.slot) {
            Some((_, members)) => members.push(i),
            None => slots.push((line.slot.clone(), vec![i])),
        }
    }
    let mut groups: Vec<((Uuid, String), Vec<usize>, bool)> = Vec::new();
    for (slot, members) in &slots {
        let rows = members.iter().map(|i| lines[*i].rows).max().unwrap_or(1);
        let filled: Vec<u64> = (1..=rows)
            .filter(|row| given.rows.contains(&(slot.clone(), *row)))
            .collect();
        let needs = |n: &str| {
            members
                .iter()
                .any(|i| lines[*i].necessity.as_deref() == Some(n))
        };
        if needs("required") {
            for row in (1..=rows).filter(|row| !filled.contains(row)) {
                let row = (rows > 1).then_some(row);
                findings.push(missing(&graph, &lines, members, Need::Row(row)));
            }
        } else if needs("at_least_one_row") && filled.is_empty() {
            findings.push(missing(&graph, &lines, members, Need::AnyRow));
        }
        // A one_of line belongs to its group whatever else shares its slot.
        for i in members {
            let line = &lines[*i];
            if line.necessity.as_deref() != Some("one_of") {
                continue;
            }
            let Some(group) = &line.group else {
                continue;
            };
            let key = (line.form.id, normalize(group));
            match groups.iter_mut().find(|(k, _, _)| *k == key) {
                Some((_, list, any)) => {
                    list.push(*i);
                    *any |= !filled.is_empty();
                }
                None => groups.push((key, vec![*i], !filled.is_empty())),
            }
        }
    }
    for (_, members, any) in &groups {
        let slot = &lines[members[0]].slot;
        let already_required = members.iter().all(|i| &lines[*i].slot == slot)
            && slots.iter().any(|(key, indices)| {
                key == slot
                    && indices.iter().any(|i| {
                        matches!(
                            lines[*i].necessity.as_deref(),
                            Some("required" | "at_least_one_row")
                        )
                    })
            });
        if !any && !already_required {
            findings.push(missing(&graph, &lines, members, Need::Group));
        }
    }
    // A line asked of someone that no field backs yet stays open.
    for (form, item) in &unbound {
        if !matches!(
            necessities
                .get(&item.id)
                .map(String::as_str)
                .or_else(|| prop(item, "necessity").and_then(Value::as_str)),
            Some("required" | "one_of" | "at_least_one_row")
        ) {
            continue;
        }
        let about = prop_text(item, "about").map(|s| normalize(&s));
        if !asked_item(&graph, form.id, item.id, about.as_ref(), &gates, &subjects) {
            not_asked += 1;
            continue;
        }
        findings.push(unbound_line(form, item));
    }
    // Each line of a checked form that requires a document attached, and
    // whether the answers ask for it, by the same rule gates as the lines
    // above (ADR-222 A12.1).
    let mut requiring: Vec<Value> = Vec::new();
    for form in &set {
        let Some(key) = graph.key(form.id) else {
            continue;
        };
        for item in graph.of_type(FORM_ITEM) {
            if prop_text(item, "form_key").as_deref() != Some(key.as_str())
                || line_relation(item) != "requires"
            {
                continue;
            }
            let about = prop_text(item, "about").map(|s| normalize(&s));
            let asked = asked_item(&graph, form.id, item.id, about.as_ref(), &gates, &subjects);
            let necessity = if asked {
                necessities
                    .get(&item.id)
                    .cloned()
                    .or_else(|| prop_text(item, "necessity"))
            } else {
                prop_text(item, "necessity")
            };
            // `line` names the line itself: two lines of one revision may share a label and
            // a document type, and differ by subject.
            let mut row = json!({
                "form": prop_text(form, "form_id"),
                "revision": prop_text(form, "revision"),
                "line": item.id.to_string(),
                "item": label(item),
                "document_type": prop_text(item, "document_type"),
                "necessity": necessity,
                "asked": asked,
            });
            if let Some(subject) = prop_text(item, "about") {
                row["about"] = json!(subject);
            }
            if let Some(group) = prop_text(item, "group") {
                row["group"] = json!(group);
            }
            requiring.push(row);
        }
    }
    requiring.sort_by_cached_key(|row| {
        ["form", "revision", "item", "document_type", "line"]
            .map(|key| row[key].as_str().unwrap_or_default().to_owned())
    });

    // Each constraint a checked form declares, over the answers to its two
    // lines. A line with no answer is reported missing, not compared.
    let mut constraints_unchecked = Vec::new();
    for form in &set {
        let Some(list) = prop(form, "constraints").and_then(Value::as_array) else {
            continue;
        };
        for constraint in list {
            let must = constraint
                .get("must")
                .and_then(Value::as_str)
                .unwrap_or("match");
            let ends: Vec<Vec<usize>> = constraint
                .get("lines")
                .and_then(Value::as_array)
                .map(|ends| {
                    ends.iter()
                        .map(|end| end_lines(&graph, &lines, form.id, end))
                        .collect()
                })
                .unwrap_or_default();
            let mut unchecked_because = |reason: String| {
                constraints_unchecked.push(json!({
                    "form": cite(form),
                    "constraint": constraint,
                    "reason": reason,
                }));
            };
            let names_computed = constraint
                .get("lines")
                .and_then(Value::as_array)
                .is_some_and(|ends| {
                    ends.iter()
                        .any(|end| end_computed(&graph, &computing, form.id, end))
                });
            if names_computed {
                unchecked_because(
                    "a line it names is computed, and no call evaluates a computed line".to_owned(),
                );
                continue;
            }
            if ends.len() != 2 || ends.iter().any(Vec::is_empty) {
                unchecked_because("a line it names is not printed on the form".to_owned());
                continue;
            }
            // A line that is not asked holds no answer to compare.
            if ends.iter().any(|m| {
                !m.iter()
                    .any(|i| asked(&graph, &lines[*i], &gates, &subjects))
            }) {
                continue;
            }
            let (a, b) = (&lines[ends[0][0]], &lines[ends[1][0]]);
            let comparison = |line: &Line<'_>| {
                graph
                    .get(line.slot.2)
                    .and_then(|f| prop_text(f, "comparison"))
                    .unwrap_or_else(|| "exact".to_owned())
            };
            let (by_a, by_b) = (comparison(a), comparison(b));
            if by_a != by_b {
                unchecked_because(format!(
                    "\"{}\" compares by \"{by_a}\" and \"{}\" by \"{by_b}\"",
                    label(a.item),
                    label(b.item)
                ));
                continue;
            }
            let answered = |line: &Line<'_>| -> BTreeMap<u64, &ComparedAnswer> {
                given
                    .texts
                    .iter()
                    .filter(|((slot, _), _)| *slot == line.slot)
                    .map(|((_, row), filled)| (*row, filled))
                    .collect()
            };
            let repeats = |members: &[usize]| members.iter().any(|i| lines[*i].rows > 1);
            let (given_a, given_b) = (answered(a), answered(b));
            let (many_a, many_b) = (repeats(&ends[0]), repeats(&ends[1]));
            // Rows pair by number; a line that does not repeat pairs with
            // every row of one that does.
            let pairs: Vec<(u64, u64)> = match (many_a, many_b) {
                (false, true) if given_a.contains_key(&1) => {
                    given_b.keys().map(|row| (1, *row)).collect()
                }
                (true, false) if given_b.contains_key(&1) => {
                    given_a.keys().map(|row| (*row, 1)).collect()
                }
                (false, true) | (true, false) => Vec::new(),
                _ => given_a
                    .keys()
                    .filter(|row| given_b.contains_key(row))
                    .map(|row| (*row, *row))
                    .collect(),
            };
            // Row pairs an answer leaves nothing to compare in, reported once
            // for the constraint.
            let mut uncompared: Vec<(u64, u64)> = Vec::new();
            for (row_a, row_b) in pairs {
                let (Some(value_a), Some(value_b)) = (
                    compared_value(&by_a, given_a[&row_a]),
                    compared_value(&by_b, given_b[&row_b]),
                ) else {
                    uncompared.push((row_a, row_b));
                    continue;
                };
                let differ = must == "differ";
                if (value_a == value_b) != differ {
                    continue;
                }
                let rows = (many_a || many_b).then(|| json!([row_a, row_b]));
                findings.push(json!({
                    "kind": "constraint_unmet",
                    "must": must,
                    "form": cite(form),
                    "text": constraint.get("text"),
                    "lines": [usage(a.item), usage(b.item)],
                    "rows": rows,
                    "message": format!(
                        "{} holds \"{}\" and \"{}\" to {must}; the answers {}",
                        form_name(form),
                        label(a.item),
                        label(b.item),
                        if differ { "are the same" } else { "differ" }
                    ),
                }));
            }
            if !uncompared.is_empty() {
                let lacking = if by_a == "key" {
                    "compare by key, and an answer to them gives no key"
                } else {
                    "compare by digits, and an answer to them holds no digit"
                };
                let rows = (many_a || many_b).then(|| {
                    uncompared
                        .iter()
                        .map(|(row_a, row_b)| json!([row_a, row_b]))
                        .collect::<Vec<_>>()
                });
                constraints_unchecked.push(json!({
                    "form": cite(form),
                    "constraint": constraint,
                    "reason": format!("\"{}\" and \"{}\" {lacking}", label(a.item), label(b.item)),
                    "rows": rows,
                }));
            }
        }
    }

    let computed_lines = computed_lines(&graph, stated, &computing, &given, &gates, &subjects);
    // A rule that waits only on the channel the call did not name leaves
    // consistent as it is (ADR-223 A13.5); every other unchecked rule counts.
    let only_channel = |entry: &Value| {
        entry["reason"] == "channel_not_given"
            && entry["pending"].as_array().is_some_and(Vec::is_empty)
    };

    let mut reply = json!({
        "forms": set.iter().map(|f| cite(f)).collect::<Vec<_>>(),
        "consistent": findings.is_empty()
            && unresolved.is_empty()
            && unplaced.is_empty()
            && answers_not_asked.is_empty()
            && unchecked.iter().all(only_channel)
            && constraints_unchecked.is_empty(),
        "findings": findings,
        "unresolved_answers": unresolved,
        "unplaced_answers": unplaced,
        "answers_not_asked": answers_not_asked,
        "rules_unchecked": unchecked,
        "learned_rules": learned_rules,
        "constraints_unchecked": constraints_unchecked,
        "lines_not_asked": not_asked,
        "requiring": requiring,
        "computed_lines": computed_lines,
    });
    if let Some(channel) = channel {
        reply["channel"] = json!(channel);
    }
    Ok(reply)
}
