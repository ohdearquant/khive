//! Forms answers, document requirements and missing-value projection for the frontier.

use super::*;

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
            .is_some_and(|issuer| state.is_bound(slot, &issuer.identity_key())),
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
pub(super) fn owed_suppliers(owed: &Value) -> Vec<&Value> {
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
pub(super) fn document_holds(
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
pub(super) fn document_items(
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
    let mut facts: Vec<(&(String, Option<IdentityKey>), &FactHeld)> = state.facts.iter().collect();
    // Keep the previous presentation order; use the pair to break collisions in the old
    // colon-joined rendering without using that rendering for identity.
    facts.sort_by(|((field_a, identity_a), _), ((field_b, identity_b), _)| {
        field_a
            .cmp(field_b)
            .then_with(|| {
                identity_a
                    .as_ref()
                    .map(ToString::to_string)
                    .cmp(&identity_b.as_ref().map(ToString::to_string))
            })
            .then_with(|| identity_a.cmp(identity_b))
    });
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
            let Some(place) = state.bindings.get(slot).and_then(|bound| {
                bound
                    .iter()
                    .position(|held| held.identity_key() == *reference)
            }) else {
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
    NotThisType,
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
pub(super) struct LeftOut {
    counts: HashMap<&'static str, u64>,
    seen: HashSet<(String, String, String)>,
    /// Each required slot left unbound that a line of a checked revision waits on, with the
    /// steps that lead to that revision, in the order met.
    pub(super) waiting: Vec<(String, Vec<String>)>,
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
            LeftOutBy::NotThisType => "not_this_type",
            LeftOutBy::Optional => "optional",
            LeftOutBy::NoNecessity => "no_necessity",
            LeftOutBy::SlotUnbound => "slot_unbound",
            LeftOutBy::SubjectUnresolved => "subject_unresolved",
            LeftOutBy::LineWithoutField => "line_without_field",
            LeftOutBy::RowUnbound => "row_unbound",
        };
        *self.counts.entry(key).or_default() += 1;
    }

    pub(super) fn view(&self, keys: &[&str]) -> Value {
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
/// no subject, or why the line gives no item (A12.4): the subject was decided `not_this_type`
/// (A42), resolves to no slot or is undecided, or its slot is unbound.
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
        if check.decided_not_this_type(subject) {
            return Err(LeftOutBy::NotThisType);
        }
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

/// Asked requiring lines whose issuer class no slot of the type carries (A36.1).
/// This is informational: it includes met and missing lines, as well as asked lines
/// that wait or owe no document, before A12.4 filters the missing-item read.
pub(super) fn issuer_unmapped(
    definition: &OperationType,
    step_types: &HashMap<String, StepType>,
    evals: &HashMap<String, StepEval>,
    requiring: &Requiring,
) -> Vec<Value> {
    let lines: HashMap<(&str, &str, &str), &RequiringLine> = requiring
        .lines
        .values()
        .flatten()
        .map(|line| {
            (
                (
                    line.form.as_str(),
                    line.revision.as_str(),
                    line.line.as_str(),
                ),
                line,
            )
        })
        .collect();
    let mut seen = HashSet::new();
    let mut unmapped = Vec::new();
    for check in &requiring.checks {
        if check_steps(definition, step_types, evals, check).is_empty() {
            continue;
        }
        for entry in &check.requiring {
            if entry["asked"].as_bool() != Some(true) {
                continue;
            }
            let Some(line_id) = entry["line"].as_str() else {
                continue;
            };
            let key = (check.form.as_str(), check.revision.as_str(), line_id);
            let Some(line) = lines.get(&key) else {
                continue;
            };
            if !seen.insert(key) {
                continue;
            }
            let Some(Some(class)) = requiring.issuer_classes.get(&line.document_type) else {
                continue;
            };
            if issuer_slot(definition, requiring, &line.document_type).is_some() {
                continue;
            }
            let mut row = json!({"issuer_class": class, "document_type": line.document_type,
                "form": line.form, "revision": line.revision, "line": line.line});
            if let Some(subject) = entry["about"].as_str() {
                row["subject"] = json!(subject);
            }
            if let Some(group) = &line.group {
                row["group"] = json!(group);
            }
            unmapped.push(row);
        }
    }
    unmapped
}

/// A `one_of` group of a checked revision as A13.2 counts it: whether an asked member does not
/// wait, and each waiting member with its printed place and reason.
#[derive(Default)]
struct GroupWaits {
    covered: bool,
    waiting: Vec<(usize, String, LeftOutBy)>,
}

/// The requiring lines that A12.4 does not leave out (A12.5): a line the form's rules do not
/// ask, whose subject is decided `not_this_type` (A42), or whose subject's slot is unbound or
/// unresolved, gives no `document_missing`, holds no
/// unit back, and is no member of its `one_of` group. Each line left out is counted, except
/// that a `one_of` group whose every asked member waits is counted once, under the reason of
/// its first printed member (A13.2). An asked requiring line that owes no document, `optional`
/// or with no necessity, is counted under that reason when no `document` record meets it,
/// whatever its slot, unless its slot is optional and unbound (A13.1).
pub(super) fn asked_requiring(
    definition: &OperationType,
    step_types: &HashMap<String, StepType>,
    evals: &HashMap<String, StepEval>,
    state: &State,
    requiring: &Requiring,
    left_out: &mut LeftOut,
) -> Requiring {
    let mut dropped: HashSet<(String, String, String)> = HashSet::new();
    let mut printed: HashMap<(String, String, String), usize> = HashMap::new();
    let mut necessities: HashMap<(String, String, String), Option<String>> = HashMap::new();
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
                None | Some("not_stated") => Some(LeftOutBy::NoNecessity),
                Some(_) => continue,
            };
            let line = entry["line"].as_str().unwrap_or_default().to_owned();
            necessities.insert(
                (check.form.clone(), check.revision.clone(), line.clone()),
                entry["necessity"].as_str().map(str::to_owned),
            );
            let about = entry["about"].as_str();
            let reason = if entry["asked"].as_bool() == Some(false) {
                Some(LeftOutBy::Rule)
            } else {
                match (line_slot(definition, state, check, about).err(), not_owed) {
                    // A subject outside the type owes nothing, whatever the line's necessity
                    // (A42).
                    (Some(by @ (LeftOutBy::OptionalSlotUnbound | LeftOutBy::NotThisType)), _) => {
                        Some(by)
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
                .map(|line| {
                    let mut line = line.clone();
                    if let Some(necessity) = necessities.get(&(
                        line.form.clone(),
                        line.revision.clone(),
                        line.line.clone(),
                    )) {
                        line.necessity = necessity.clone();
                    }
                    line
                })
                .collect();
            (document_type.clone(), kept)
        })
        .collect();
    Requiring {
        lines,
        issuer_classes: requiring.issuer_classes.clone(),
        issuer_roles: requiring.issuer_roles.clone(),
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
/// whose `lines_not_asked` is absent or not a count, with a finding whose `kind` is not a string,
/// or with a `requiring` entry that does not say whether it is `asked`, is refused naming the
/// key: read as empty, zero, passed over or asked, a check that did not run would read as one
/// that found nothing. Findings of another named kind are passed over. The kept findings then
/// pass [`check_findings`].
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
    if findings.iter().any(|finding| !finding["kind"].is_string()) {
        return Err(format!("{of} listed a finding with no `kind`"));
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
    super::check_findings(check)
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
pub(super) fn value_items(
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
            let necessity = finding["necessity"].as_str().unwrap_or_else(|| {
                if group.is_some() {
                    "one_of"
                } else if ids
                    .iter()
                    .filter_map(|id| check.items.get(*id))
                    .any(|view| view["necessity"] == "required")
                {
                    "required"
                } else {
                    "at_least_one_row"
                }
            });
            let row = finding["row"].as_u64();
            let identity: Option<&Identity> = match placed {
                None => None,
                Some((slot, bound)) => {
                    if necessity == "one_of" {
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
